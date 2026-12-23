//! A zero-byte datagram latches the supervisor's receive queue. An abstract
//! socket has no filesystem entry another process could unlink or replace.

use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::os::linux::net::SocketAddrExt;
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result, ensure};
use tokio::process::Command;

use super::{enter::Sandbox, evidence, upload::MAX_FILE_BYTES};

const SOCKET_VAR: &str = "AGENTIC_JOB_FINDING_SOCKET";
pub(super) const BUNDLE: &str = "run.tar.gpg";
const SUPERVISOR_LOG: &str = "supervisor.log";
const MAX_SUPERVISOR_LOG: u64 = 1 << 20;

#[derive(Clone, Copy, Debug)]
pub(super) enum Failure {
    CertificateUnusable,
    BundleTooLarge,
    Storage,
    Other,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::CertificateUnusable => "certificate_unusable",
            Self::BundleTooLarge => "bundle_too_large",
            Self::Storage => "storage_failure",
            Self::Other => "other",
        })
    }
}

impl std::error::Error for Failure {}

/// Read the action's existing stderr spool, not a file from the work tree.
/// Skip unavailable or oversized spools rather than retaining a truncated
/// string that might cut a secret in half.
pub(super) fn supervisor_log(redactor: &super::log::Shared) -> Option<String> {
    let path = "/proc/self/fd/2";
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_SUPERVISOR_LOG + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_SUPERVISOR_LOG {
        return None;
    }
    Some(redactor.with(|r| r.redact(&String::from_utf8_lossy(&bytes)).into_owned()))
}

pub struct Latch {
    receiver: UnixDatagram,
}

impl Latch {
    pub(super) fn new(sandbox: &mut Sandbox) -> Result<Self> {
        let (latch, name) = Self::bind()?;
        sandbox.set_var(SOCKET_VAR, Some(&name));
        Ok(latch)
    }

    fn bind() -> Result<(Self, String)> {
        let id = std::fs::read_to_string("/proc/sys/kernel/random/uuid")?;
        let name = format!("agentic-job-finding-{}", id.trim());
        let receiver = UnixDatagram::bind_addr(&SocketAddr::from_abstract_name(&name)?)?;
        receiver.set_nonblocking(true)?;
        Ok((Self { receiver }, name))
    }

    /// Sample once, after the session ends. On error never release plaintext.
    pub(super) fn flagged(&self) -> bool {
        // Keep the address bound, but reject all subsequent sends before
        // sampling the queue. A successful send cannot race this decision.
        if self.receiver.shutdown(std::net::Shutdown::Read).is_err() {
            return true;
        }
        !matches!(self.receiver.recv(&mut []), Err(e) if e.kind() == ErrorKind::WouldBlock)
    }
}

pub fn flag() -> Result<()> {
    let name = std::env::var(SOCKET_VAR).context("not in an agentic-job run")?;
    let sender = UnixDatagram::unbound()?;
    sender.set_nonblocking(true)?;
    // A full receive queue already holds a flag.
    match sender.send_to_addr(&[], &SocketAddr::from_abstract_name(name)?) {
        Err(e) if e.kind() == ErrorKind::WouldBlock => Ok(()),
        result => result.map(drop).context("flagging the run"),
    }
}

/// ARTIFACTS is a fresh private directory of gated results, never --out or
/// the raw work tree. The caller alone can give the result the upload name.
pub(super) async fn encrypt(
    artifacts: PathBuf,
    evidence: Option<evidence::Pending>,
    cert: &str,
    out: &Path,
    diagnostics: Option<String>,
) -> Result<tempfile::NamedTempFile> {
    if let Some(evidence) = evidence {
        let artifacts = artifacts.clone();
        tokio::task::spawn_blocking(move || evidence.bundle(&artifacts).context(Failure::Storage))
            .await
            .context("bundling run evidence")??;
    }
    encrypt_with_diagnostics(
        artifacts,
        cert,
        out,
        diagnostics,
        Limits {
            tar: MAX_FILE_BYTES,
            ciphertext: MAX_FILE_BYTES,
        },
    )
    .await
}

#[derive(Clone, Copy)]
struct Limits {
    tar: u64,
    ciphertext: u64,
}

/// The diagnostics are optional. If the enriched bundle hits a size or storage
/// limit, discard that attempt and try the original under the same limits.
async fn encrypt_with_diagnostics(
    artifacts: PathBuf,
    cert: &str,
    out: &Path,
    diagnostics: Option<String>,
    limits: Limits,
) -> Result<tempfile::NamedTempFile> {
    if diagnostics.is_some() {
        match encrypt_once(artifacts.clone(), cert, out, diagnostics, limits).await {
            Err(err)
                if matches!(
                    err.downcast_ref(),
                    Some(Failure::BundleTooLarge | Failure::Storage)
                ) => {}
            result => return result,
        }
    }
    encrypt_once(artifacts, cert, out, None, limits).await
}

async fn encrypt_once(
    artifacts: PathBuf,
    cert: &str,
    out: &Path,
    diagnostics: Option<String>,
    limits: Limits,
) -> Result<tempfile::NamedTempFile> {
    let home = tempfile::tempdir().context(Failure::Storage)?;
    let recipient = home.path().join("recipient.asc");
    std::fs::write(&recipient, cert).context(Failure::Storage)?;
    let ciphertext = tempfile::NamedTempFile::new_in(out).context(Failure::Storage)?;
    let (input, archive) = std::io::pipe().context("opening archive pipe")?;
    let (encrypted, output) = std::io::pipe().context("opening ciphertext pipe")?;
    let child = Command::new("/usr/bin/gpg")
        .kill_on_drop(true)
        .env_clear()
        .args(["--no-options", "--batch", "--homedir"])
        .arg(home.path())
        .args(["--trust-model", "always", "--recipient-file"])
        .arg(recipient)
        .args(["--status-fd", "2", "--output", "-", "--encrypt"])
        .stdin(input)
        .stdout(output)
        .stderr(Stdio::piped())
        .spawn()
        .context("starting OpenPGP encryption")?;
    // Dropping this future kills GnuPG and closes its pipe ends. Neither
    // blocking worker can publish, even if it is still unwinding.
    let packing = tokio::task::spawn_blocking(move || -> Result<bool> {
        let mut exceeded = false;
        let mut tar = tar::Builder::new(BoundedWriter {
            inner: archive,
            remaining: limits.tar,
            exceeded: &mut exceeded,
        });
        tar.follow_symlinks(false);
        let packed = (|| -> std::io::Result<()> {
            tar.append_dir_all(".", artifacts)?;
            if let Some(diagnostics) = diagnostics {
                let mut header = tar::Header::new_gnu();
                header.set_mode(0o600);
                header.set_size(diagnostics.len() as u64);
                tar.append_data(&mut header, SUPERVISOR_LOG, diagnostics.as_bytes())?;
            }
            tar.into_inner()?.flush()
        })();
        // GnuPG can close stdin before packing finishes (e.g. on a bad
        // recipient). Wait for its status rather than racing the pipe error.
        match packed {
            Ok(()) => Ok(true),
            Err(_) if exceeded => Err(Failure::BundleTooLarge.into()),
            Err(err) if err.kind() == ErrorKind::BrokenPipe => Ok(false),
            Err(err) => Err(err.into()),
        }
    });
    let receiving = tokio::task::spawn_blocking(move || -> Result<_> {
        let mut ciphertext = ciphertext;
        let received = std::io::copy(&mut encrypted.take(limits.ciphertext + 1), &mut ciphertext)
            .context(Failure::Storage)?;
        ensure!(received <= limits.ciphertext, Failure::BundleTooLarge);
        Ok(ciphertext)
    });
    // Each worker drops its pipe on error. Wait for both workers and GnuPG
    // to release the failed attempt's resources before allowing a retry.
    let (packed, ciphertext, output) = tokio::join!(packing, receiving, child.wait_with_output());
    let packed = packed.context("packing run artifacts")??;
    let ciphertext = ciphertext.context("collecting ciphertext")??;
    let output = output.context("waiting for OpenPGP encryption")?;
    if !output.status.success()
        && output
            .stderr
            .split(|&byte| byte == b'\n')
            .any(|line| line.starts_with(b"[GNUPG:] INV_RECP ") || line == b"[GNUPG:] NO_RECP 0")
    {
        return Err(Failure::CertificateUnusable.into());
    }
    ensure!(packed && output.status.success(), Failure::Other);
    Ok(ciphertext)
}

struct BoundedWriter<'a, W> {
    inner: W,
    remaining: u64,
    exceeded: &'a mut bool,
}

impl<W: Write> Write for BoundedWriter<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() as u64 > self.remaining {
            *self.exceeded = true;
            return Err(std::io::Error::other(Failure::BundleTooLarge));
        }
        let n = self.inner.write(bytes)?;
        self.remaining -= n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn finding_delivers_bundle_without_diagnostics_at_either_cap() {
        use std::fmt::Write as _;

        let keys = tempfile::tempdir().unwrap();
        let gpg = |args: &[&str]| {
            let output = std::process::Command::new("/usr/bin/gpg")
                .arg("--no-options")
                .arg("--homedir")
                .arg(keys.path())
                .arg("--batch")
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{:?}", output.stderr);
            output.stdout
        };
        gpg(&[
            "--pinentry-mode",
            "loopback",
            "--passphrase",
            "",
            "--quick-generate-key",
            "finding@example.invalid",
            "rsa2048",
            "encrypt",
            "1d",
        ]);
        let cert = String::from_utf8(gpg(&["--armor", "--export"])).unwrap();
        let artifacts = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let finding = "original finding payload";
        std::fs::write(artifacts.path().join("finding.txt"), finding).unwrap();
        let mut diagnostics = String::new();
        for i in 0..10_000 {
            writeln!(diagnostics, "{i}").unwrap();
        }
        let roomy = 128 * 1024;
        for limits in [
            Limits {
                tar: 2560, // Root header, a one-block file, and two end blocks.
                ciphertext: roomy,
            },
            Limits {
                tar: roomy,
                ciphertext: 4096, // The diagnostic sequence exceeds this even compressed.
            },
        ] {
            let archive = artifacts.path().to_owned();
            let attempt = encrypt_once(
                archive.clone(),
                &cert,
                out.path(),
                Some(diagnostics.clone()),
                limits,
            )
            .await;
            assert!(matches!(
                attempt.unwrap_err().downcast_ref(),
                Some(Failure::BundleTooLarge)
            ));
            let delivered = encrypt_with_diagnostics(
                archive,
                &cert,
                out.path(),
                Some(diagnostics.clone()),
                limits,
            )
            .await
            .unwrap();
            let bytes = gpg(&["--decrypt", delivered.path().to_str().unwrap()]);
            let unpacked = tempfile::tempdir().unwrap();
            tar::Archive::new(bytes.as_slice())
                .unpack(unpacked.path())
                .unwrap();
            assert!(!unpacked.path().join(SUPERVISOR_LOG).exists());
            assert_eq!(
                std::fs::read_to_string(unpacked.path().join("finding.txt")).unwrap(),
                finding
            );
        }
    }
}
