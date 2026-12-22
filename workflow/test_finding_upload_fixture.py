"""Check which partial downloads can be retried without accepting them."""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


class FindingUploadFixtureTests(unittest.TestCase):
    def test_only_incomplete_downloads_request_a_retry(self):
        script = Path(__file__).with_name("finding-upload-fixture.py")
        proposal = "finding-1-unflagged-safe-outputs/proposal"
        cases = [
            (proposal, b"fixture hand-back", True),
            ("proposal", b"fixture hand-back", True),  # Single match extracts flat.
            (proposal, b"wrong bytes", False),
            ("finding-1-withheld-safe-outputs/proposal", b"fixture hand-back", False),
        ]
        for filename, contents, retry in cases:
            with self.subTest(filename=filename, contents=contents), tempfile.TemporaryDirectory() as temp:
                root = Path(temp) / "1"
                bundle = root / "encrypted/out/run.tar.gpg"
                bundle.parent.mkdir(parents=True)
                bundle.write_bytes(b"opaque fixture")
                receipt = root / "unflagged/evidence-uploaded"
                receipt.parent.mkdir()
                receipt.write_text(f"1:1:{'0' * 64}")
                downloads = Path(temp) / "downloaded"
                file = downloads / filename
                file.parent.mkdir(parents=True)
                file.write_bytes(contents)
                output = Path(temp) / "output"
                output.touch()
                command = [sys.executable, str(script), str(root), str(downloads)]
                env = dict(os.environ, GITHUB_OUTPUT=str(output))
                early = subprocess.run(command + ["--retry-missing"], env=env, capture_output=True)
                self.assertEqual(early.returncode, 0 if retry else 1, early.stderr)
                self.assertEqual(output.read_text().splitlines(), ["missing=true"] if retry else [])
                final = subprocess.run(command, env=env, capture_output=True)
                self.assertEqual(final.returncode, 1, final.stderr)
