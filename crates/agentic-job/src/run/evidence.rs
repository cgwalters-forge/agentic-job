//! The opt-in live evidence (`[session] upload-evidence`): while the agent
//! runs, small numbered artifacts of what a lost runner would otherwise
//! take with it. A hosted runner lost in the agent's step leaves no job
//! log and no transcript, which is packed only when the run ends.
//!
//! Every `EVERY`, and at each budget notice, a snapshot holds its number,
//! minute and trigger and the resource samples so far
//! (`session::sampler`). It is zipped and uploaded as `PREFIX`
//! `agent-evidence-N` through the runner's artifact service, which an
//! observer can download from a run that never ends.
//!
//! Only counts and times: no text of the agent's, its logs or its
//! session. Those are published only at the end of the run, after the
//! gate and the check that the repositories are public
//! (`run/action.yml`); a snapshot is published while the run's token is
//! live, and before either, so it holds nothing a redaction or a
//! visibility check would have to vouch for.
//!
//! The service's token is not passed to the agent: no `ACTIONS_*`
//! variable reaches it (`session::process`). The agent is `run`'s user,
//! though, and like any step of the job can come by the token in other
//! ways (docs/workflow.md, "Which tokens reach what"): this adds no
//! write the agent did not already have.

use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::Engine;
use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};

use crate::session::Samples;

/// What the runner gives JavaScript actions, and `run/action.yml` passes
/// on to `run` where the configuration asks for evidence.
pub const RUNTIME_TOKEN_VAR: &str = "ACTIONS_RUNTIME_TOKEN";
pub const RESULTS_URL_VAR: &str = "ACTIONS_RESULTS_URL";
/// The run's artifact prefix (`run.json`'s `artifact_prefix`), put
/// before each snapshot's name.
pub const PREFIX_VAR: &str = "AGENTIC_JOB_ARTIFACT_PREFIX";
const NAME: &str = "agent-evidence-";
const EVERY: Duration = Duration::from_secs(5 * 60);
/// About every five minutes of the longest job, 360 minutes, with its
/// notices: GitHub keeps at most 500 artifacts a job.
const MAX_SNAPSHOTS: u32 = 80;
/// As long as the transcript is kept (`run/action.yml`), or the
/// repository's limit (`RETENTION_VAR`) where that is shorter.
const RETENTION_DAYS: i64 = 30;
const RETENTION_VAR: &str = "GITHUB_RETENTION_DAYS";
const MAX_ANSWER_BYTES: u64 = 64 << 10;
const HTTP_TIMEOUT: Duration = Duration::from_secs(60);
const SERVICE: &str = "twirp/github.actions.results.api.v1.ArtifactService/";
/// The scope of the runtime token that names the run and the job to the
/// results service: `Actions.Results:RUN:JOB`.
const RESULTS_SCOPE: &str = "Actions.Results:";
const ARTIFACT_VERSION: u32 = 4;
const USER_AGENT: &str = "agentic-job";
const SNAPSHOT_FILE: &str = "snapshot.json";

/// The runner's artifact service, as the runtime token reaches it.
#[derive(Clone)]
pub struct Service {
    url: String,
    token: String,
    run: String,
    job: String,
    http: ureq::Agent,
    /// How long each artifact is kept.
    retention_days: i64,
}

impl Service {
    /// The service of this job, from `RUNTIME_TOKEN_VAR` and
    /// `RESULTS_URL_VAR`, through the egress proxy where there is one.
    pub fn from_env() -> Result<Self> {
        let var = |name: &str| {
            std::env::var(name)
                .ok()
                .filter(|value| !value.is_empty())
                .with_context(|| {
                    format!(
                        "{name} is not set: run/action.yml passes it where [session] upload-evidence is set"
                    )
                })
        };
        let mut service = Self::new(&var(RESULTS_URL_VAR)?, var(RUNTIME_TOKEN_VAR)?, http())?;
        let limit = std::env::var(RETENTION_VAR)
            .ok()
            .and_then(|d| d.parse().ok());
        if let Some(limit) = limit.filter(|&days: &i64| days > 0) {
            service.retention_days = service.retention_days.min(limit);
        }
        Ok(service)
    }

    fn new(url: &str, token: String, http: ureq::Agent) -> Result<Self> {
        let (run, job) = backend_ids(&token)?;
        Ok(Self {
            url: url.trim_end_matches('/').to_owned(),
            token,
            run,
            job,
            http,
            retention_days: RETENTION_DAYS,
        })
    }

    /// Uploads ZIP as the artifact NAME and returns its ID: created,
    /// put where the service says, and finalized with its size and hash.
    pub fn upload(&self, name: &str, zip: &[u8]) -> Result<String> {
        let expires = chrono::Utc::now() + chrono::Duration::days(self.retention_days);
        let request = json!({
            "workflow_run_backend_id": self.run,
            "workflow_job_run_backend_id": self.job,
            "name": name,
            "version": ARTIFACT_VERSION,
            "expires_at": expires.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        });
        let created = self.call("CreateArtifact", &request)?;
        let to = created["signed_upload_url"]
            .as_str()
            .context("the artifact service gave no upload URL")?;
        // The URL is signed: it is never logged, and needs no token.
        self.http
            .put(to)
            .header("x-ms-blob-type", "BlockBlob")
            .header("Content-Type", "application/zip")
            .header("User-Agent", USER_AGENT)
            .send(zip)
            .map_err(|err| failed("the artifact store", &err))?;
        let hash = ring::digest::digest(&ring::digest::SHA256, zip);
        let hex: String = hash.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        // Protobuf's JSON: an int64 is a string.
        let request = json!({
            "workflow_run_backend_id": self.run,
            "workflow_job_run_backend_id": self.job,
            "name": name,
            "size": zip.len().to_string(),
            "hash": format!("sha256:{hex}"),
        });
        let finalized = self.call("FinalizeArtifact", &request)?;
        match &finalized["artifact_id"] {
            Value::String(id) => Ok(id.clone()),
            Value::Number(id) => Ok(id.to_string()),
            _ => bail!("the artifact service gave no artifact ID"),
        }
    }

    /// Calls the service's METHOD with REQUEST; its answer must say `ok`.
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        let mut response = self
            .http
            .post(format!("{}/{SERVICE}{method}", self.url))
            .header("Authorization", format!("Bearer {}", self.token))
            .header("Content-Type", "application/json")
            .header("User-Agent", USER_AGENT)
            .send(request.to_string())
            .map_err(|err| failed(&format!("the artifact service's {method}"), &err))?;
        let answer = response
            .body_mut()
            .with_config()
            .limit(MAX_ANSWER_BYTES)
            .read_to_string()
            .map_err(|err| failed(&format!("the answer to {method}"), &err))?;
        let answer: Value = serde_json::from_str(&answer)
            .with_context(|| format!("the answer to {method} is not JSON"))?;
        ensure!(
            answer["ok"] == json!(true),
            "the artifact service refused {method}"
        );
        Ok(answer)
    }
}

/// The client of the services, through the egress proxy where there is one.
fn http() -> ureq::Agent {
    let tls =
        ureq::tls::TlsConfig::builder().root_certs(crate::sandbox::setup::agents::system_roots());
    ureq::Agent::config_builder()
        .tls_config(tls.build())
        .timeout_global(Some(HTTP_TIMEOUT))
        .max_redirects(0)
        .build()
        .into()
}

/// What failed, by the status only: the error of a transport may name
/// where it went.
fn failed(what: &str, err: &ureq::Error) -> anyhow::Error {
    match err {
        ureq::Error::StatusCode(status) => anyhow!("{what} answered {status}"),
        ureq::Error::Timeout(_) => anyhow!("{what} did not answer in time"),
        _ => anyhow!("{what} could not be reached"),
    }
}

/// The run and the job the runtime TOKEN is for, from its `scp` claim.
/// The token is not checked here: the service checks it.
fn backend_ids(token: &str) -> Result<(String, String)> {
    let payload = token
        .split('.')
        .nth(1)
        .context("the runtime token is not a JWT")?;
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .context("the runtime token's claims are not base64")?;
    let claims: Value =
        serde_json::from_slice(&payload).context("the runtime token's claims are not JSON")?;
    let scopes = claims["scp"].as_str().unwrap_or_default();
    scopes
        .split(' ')
        .find_map(|scope| {
            let (run, job) = scope.strip_prefix(RESULTS_SCOPE)?.split_once(':')?;
            (!run.is_empty() && !job.is_empty()).then(|| (run.to_owned(), job.to_owned()))
        })
        .context("the runtime token names no run for the results service")
}

/// Why a snapshot was taken.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Trigger {
    Clock,
    Notice,
}

impl Trigger {
    fn as_str(self) -> &'static str {
        match self {
            Self::Clock => "clock",
            Self::Notice => "budget notice",
        }
    }
}

/// The uploads of a run.
pub struct Evidence {
    pub service: Service,
    /// Put before each name; checked by [`prefix`].
    pub prefix: String,
    /// The session's resource samples; none for a run that samples none.
    pub samples: Option<Samples>,
}

/// The uploads, while they go on.
pub struct Running {
    task: JoinHandle<()>,
    stopped: Arc<AtomicBool>,
}

impl Running {
    /// Takes no further snapshot. One being uploaded may still finish.
    pub fn stop(self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.task.abort();
    }
}

/// The run's artifact prefix from `PREFIX_VAR`, as `run.json` says it.
pub fn prefix() -> Result<String> {
    let prefix = std::env::var(PREFIX_VAR).unwrap_or_default();
    ensure!(
        crate::external::is_artifact_prefix(&prefix),
        "{PREFIX_VAR} is not an artifact prefix"
    );
    Ok(prefix)
}

impl Evidence {
    /// Takes and uploads snapshots, each `EVERY` and at each NOTICE, until
    /// `MAX_SNAPSHOTS` or until stopped.
    pub fn start(self, notice: Arc<Notify>) -> Running {
        let stopped = Arc::new(AtomicBool::new(false));
        let evidence = Arc::new(self);
        let flag = stopped.clone();
        let task = tokio::spawn(async move {
            let mut schedule = Schedule::new();
            while let Some((n, trigger, minute)) = schedule.next(&notice).await {
                let (evidence, flag) = (evidence.clone(), flag.clone());
                let done =
                    tokio::task::spawn_blocking(move || evidence.upload(n, trigger, minute, &flag))
                        .await
                        .map_err(anyhow::Error::from)
                        .and_then(|result| result);
                match done {
                    Ok(Some(name)) => eprintln!("Evidence #{n} at minute {minute}: {name}"),
                    Ok(None) => {}
                    Err(err) => eprintln!("warning: evidence #{n}: {err:#}"),
                }
            }
        });
        Running { task, stopped }
    }

    /// Takes snapshot N and uploads it; the artifact's name, or none if
    /// the run was stopped first.
    fn upload(
        &self,
        n: u32,
        trigger: Trigger,
        minute: u64,
        stopped: &AtomicBool,
    ) -> Result<Option<String>> {
        if stopped.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let zip = self.snapshot(n, trigger, minute)?;
        let name = format!("{}{NAME}{n}", self.prefix);
        let id = self.service.upload(&name, &zip)?;
        Ok(Some(format!(
            "uploaded as {name} ({} bytes, ID {id})",
            zip.len()
        )))
    }
}

/// When snapshots are taken: `EVERY` after the start and at each notice,
/// at most `MAX_SNAPSHOTS` times.
struct Schedule {
    started: Instant,
    tick: tokio::time::Interval,
    taken: u32,
}

impl Schedule {
    fn new() -> Self {
        let started = Instant::now();
        let mut tick = tokio::time::interval_at(started + EVERY, EVERY);
        // A host too loaded to keep time delays the next snapshot rather
        // than bunching them up.
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Self {
            started,
            tick,
            taken: 0,
        }
    }

    /// Waits for the next snapshot: its number, why it is taken and the
    /// minute of the run; none after the last. A notice while a snapshot
    /// is taken is kept for the next.
    async fn next(&mut self, notice: &Notify) -> Option<(u32, Trigger, u64)> {
        if self.taken == MAX_SNAPSHOTS {
            return None;
        }
        let trigger = tokio::select! {
            _ = self.tick.tick() => Trigger::Clock,
            () = notice.notified() => Trigger::Notice,
        };
        self.taken += 1;
        Some((self.taken, trigger, self.started.elapsed().as_secs() / 60))
    }
}

impl Evidence {
    /// Snapshot N as a zip: `SNAPSHOT_FILE`, and the samples so far, which
    /// are numbers only.
    fn snapshot(&self, n: u32, trigger: Trigger, minute: u64) -> Result<Vec<u8>> {
        let snapshot = json!({"n": n, "minute": minute, "trigger": trigger.as_str()});
        let mut files = vec![(SNAPSHOT_FILE, (snapshot.to_string() + "\n").into_bytes())];
        let resources = self.samples.as_ref().and_then(Samples::jsonl);
        files.extend(resources.map(|jsonl| (crate::session::RESOURCES_FILE, jsonl)));
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, bytes) in files {
            zip.start_file(name, options)?;
            zip.write_all(&bytes)?;
        }
        Ok(zip.finish()?.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::{BufRead, BufReader, Read};
    use std::net::TcpListener;
    use std::sync::Mutex;

    use super::*;

    /// A runtime token's shape, built here so that no JWT is in the source.
    fn token(scopes: &str) -> String {
        let encode = |text: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(text);
        let claims = json!({"scp": scopes}).to_string();
        format!("{}.{}.sig", encode("{}"), encode(&claims))
    }

    #[test]
    fn backend_ids_come_from_the_results_scope() {
        let cases = [
            (
                "Actions.GenericRead:00000000 Actions.Results:run-1:job-2",
                Some(("run-1", "job-2")),
            ),
            ("Actions.GenericRead:00000000", None),
            ("Actions.Results::job-2", None),
        ];
        for (scopes, want) in cases {
            let got = backend_ids(&token(scopes)).ok();
            let want = want.map(|(r, j)| (r.to_owned(), j.to_owned()));
            assert_eq!(got, want, "{scopes}");
        }
        assert!(backend_ids("not a token").is_err());
    }

    /// Snapshots come `EVERY` and at each notice, numbered, and stop at
    /// `MAX_SNAPSHOTS`.
    #[tokio::test(start_paused = true)]
    async fn snapshots_on_the_clock_and_at_notices() {
        let notice = Notify::new();
        let mut schedule = Schedule::new();
        let early = tokio::time::timeout(EVERY / 2, schedule.next(&notice)).await;
        assert!(early.is_err());
        notice.notify_one();
        assert_eq!(schedule.next(&notice).await, Some((1, Trigger::Notice, 2)));
        assert_eq!(schedule.next(&notice).await, Some((2, Trigger::Clock, 5)));
        let mut last = None;
        while let Some(taken) = schedule.next(&notice).await {
            last = Some(taken);
        }
        assert_eq!(last, Some((MAX_SNAPSHOTS, Trigger::Clock, 5 * 79)));
    }

    /// What the mock artifact service was given: the artifacts created,
    /// the blobs put, and the artifacts finalized, by name, with their
    /// size and hash.
    #[derive(Default)]
    struct Store {
        created: Vec<Value>,
        blobs: BTreeMap<String, Vec<u8>>,
        finalized: BTreeMap<String, Value>,
        bearer: Vec<String>,
    }

    /// A loopback artifact service that answers as GitHub's results
    /// service and blob store do, and serves the blobs back.
    fn serve() -> (String, Arc<Mutex<Store>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        let store = Arc::new(Mutex::new(Store::default()));
        let (shared, base) = (store.clone(), root.clone());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = BufReader::new(stream.unwrap());
                let mut line = String::new();
                stream.read_line(&mut line).unwrap();
                let mut parts = line.split_whitespace();
                let (method, path) = (parts.next().unwrap().to_owned(), parts.next().unwrap());
                let path = path.to_owned();
                let mut length = 0;
                let mut bearer = None;
                loop {
                    let mut header = String::new();
                    stream.read_line(&mut header).unwrap();
                    let header = header.trim_end();
                    if header.is_empty() {
                        break;
                    }
                    let (name, value) = header.split_once(": ").unwrap();
                    match name.to_ascii_lowercase().as_str() {
                        "content-length" => length = value.parse().unwrap(),
                        "authorization" => bearer = Some(value.to_owned()),
                        _ => {}
                    }
                }
                let mut body = vec![0; length];
                stream.read_exact(&mut body).unwrap();
                let mut store = shared.lock().unwrap();
                store.bearer.extend(bearer);
                let answer = match (method.as_str(), path.as_str()) {
                    ("POST", p) if p.ends_with("/CreateArtifact") => {
                        let request: Value = serde_json::from_slice(&body).unwrap();
                        let name = request["name"].as_str().unwrap().to_owned();
                        store.created.push(request);
                        json!({"ok": true, "signed_upload_url": format!("{base}/blob/{name}?sig=x")})
                            .to_string()
                            .into_bytes()
                    }
                    ("PUT", p) => {
                        let name = p.trim_start_matches("/blob/").split('?').next().unwrap();
                        store.blobs.insert(name.to_owned(), body);
                        Vec::new()
                    }
                    ("POST", p) if p.ends_with("/FinalizeArtifact") => {
                        let request: Value = serde_json::from_slice(&body).unwrap();
                        let name = request["name"].as_str().unwrap().to_owned();
                        store.finalized.insert(name, request);
                        json!({"ok": true, "artifact_id": "7"})
                            .to_string()
                            .into_bytes()
                    }
                    ("GET", p) => store
                        .blobs
                        .get(p.trim_start_matches("/blob/"))
                        .cloned()
                        .unwrap_or_default(),
                    _ => panic!("unexpected {method} {path}"),
                };
                drop(store);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                    answer.len()
                );
                let stream = stream.get_mut();
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(&answer).unwrap();
            }
        });
        (root, store)
    }

    fn http() -> ureq::Agent {
        ureq::Agent::config_builder()
            .proxy(None)
            .timeout_global(Some(Duration::from_secs(10)))
            .build()
            .into()
    }

    /// At a budget notice, while the session still runs, a snapshot is
    /// uploaded, finalized and downloadable.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_snapshot_is_downloadable_before_the_run_ends() {
        let (root, store) = serve();
        let runtime = token("Actions.Results:run-1:job-2");
        let evidence = Evidence {
            service: Service::new(&format!("{root}/"), runtime.clone(), http()).unwrap(),
            prefix: "p-".into(),
            samples: Some(Samples::default()),
        };
        let notice = Arc::new(Notify::new());
        let running = evidence.start(notice.clone());
        notice.notify_one();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        let finalized = loop {
            if let Some(f) = store.lock().unwrap().finalized.get("p-agent-evidence-1") {
                break f.clone();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no snapshot was uploaded"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(finalized["workflow_run_backend_id"], "run-1");
        assert_eq!(finalized["workflow_job_run_backend_id"], "job-2");
        assert_eq!(
            store.lock().unwrap().bearer,
            [format!("Bearer {runtime}"), format!("Bearer {runtime}")],
            "the token goes to the service, not to the blob store"
        );

        let zip = http()
            .get(format!("{root}/blob/p-agent-evidence-1"))
            .call()
            .unwrap()
            .body_mut()
            .read_to_vec()
            .unwrap();
        let hash = ring::digest::digest(&ring::digest::SHA256, &zip);
        let hex: String = hash.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(finalized["hash"], format!("sha256:{hex}"));
        assert_eq!(finalized["size"], zip.len().to_string());
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip)).unwrap();
        let mut read = |name: &str| {
            let mut text = String::new();
            archive
                .by_name(name)
                .unwrap()
                .read_to_string(&mut text)
                .unwrap();
            text
        };
        let snapshot: Value = serde_json::from_str(&read(SNAPSHOT_FILE)).unwrap();
        assert_eq!(
            snapshot,
            json!({"n": 1, "minute": 0, "trigger": "budget notice"})
        );
        // No samples yet: nothing else, and no text of the agent's.
        let names: Vec<_> = archive.file_names().collect();
        assert_eq!(names, [SNAPSHOT_FILE]);
        let created = store.lock().unwrap().created.clone();
        assert_eq!(created[0]["version"], ARTIFACT_VERSION);
        assert!(created[0]["expires_at"].as_str().unwrap().ends_with('Z'));

        // Once stopped, a notice uploads nothing more.
        running.stop();
        notice.notify_one();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(store.lock().unwrap().created.len(), 1);
    }
}
