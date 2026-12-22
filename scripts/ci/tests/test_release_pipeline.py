import hashlib
from pathlib import Path
import re
import sys
import tempfile
import unittest
from unittest.mock import patch

HERE = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(HERE))
import release_assets as assets
import release_recovery as recovery

TAG = "v1.2.3-rc.1"
SHA = "a" * 40
WORKFLOW = (HERE.parents[1] / ".github/workflows/release.yml").read_text()


class Assets(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.source = Path(temp.name)
        self.dest = self.source / "release"
        for rel in assets.expected(TAG):
            file = self.source / rel
            file.parent.mkdir(exist_ok=True)
            file.write_bytes(rel.name.encode())
            digest = hashlib.sha256(file.read_bytes()).hexdigest()
            # Git Bash uses the sha256sum binary marker for Windows ZIPs.
            marker = "*" if file.suffix == ".zip" else " "
            file.with_name(file.name + ".sha256").write_bytes(
                f"{digest} {marker}{file.name}\r\n".encode()
            )

    def collect(self):
        return dict(assets.collect(TAG, self.source, self.dest))

    def test_complete_release_and_homebrew_digests(self):
        (self.source / "unrelated.zip").touch()
        outputs = self.collect()
        self.assertEqual(len(list(self.dest.iterdir())), 21)
        manifest = (self.dest / f"bifrost-{TAG}-checksums.txt").read_text().splitlines()
        self.assertEqual(len(manifest), 20)
        for line in manifest:
            digest, name = line.split()
            self.assertEqual(hashlib.sha256((self.dest / name).read_bytes()).hexdigest(), digest)
        self.assertEqual(len(outputs), 4)
        for arch, target in zip(("intel", "arm"), assets.MAC):
            self.assertIn(f"{outputs[arch + '_sha']}  bifrost-{TAG}-{target}.tar.gz", manifest)
            self.assertIn(f"{outputs['desktop_' + arch + '_sha']}  bifrost-desktop-{TAG}-{target}.dmg", manifest)

    def test_missing_empty_corrupt_or_misnamed_asset_stops_before_publication(self):
        for rel in assets.expected(TAG):
            path = self.source / rel
            data = path.read_bytes()
            path.unlink()
            with self.assertRaises(ValueError):
                self.collect()
            path.write_bytes(data)
        for data in (b"", b"corrupt"):
            path.write_bytes(data)
            with self.assertRaises(ValueError):
                self.collect()
        path.write_bytes(rel.name.encode())
        path.with_name(path.name + ".sha256").write_text(hashlib.sha256(path.read_bytes()).hexdigest() + "  other")
        with self.assertRaises(ValueError):
            self.collect()
        self.assertFalse(self.dest.exists())

    def test_one_build_per_target_and_no_duplicate_cli_compile(self):
        targets = re.findall(r"^            target: (\S+)$", WORKFLOW, re.M)
        self.assertCountEqual(targets, assets.LINUX + assets.MAC + assets.WINDOWS)
        self.assertCountEqual(re.findall(r"target: (\S+)\n +bundle_ext:", WORKFLOW),
                              assets.MAC + assets.WINDOWS)
        self.assertEqual(WORKFLOW.count("cargo build -p bifrost-cli"), 1)
        self.assertEqual(WORKFLOW.count("pnpm --dir web run build:desktop"), 1)
        self.assertIn("node scripts/prepare-tauri-sidecar.mjs release", WORKFLOW)
        self.assertIn("git push --atomic", WORKFLOW)
        self.assertLess(WORKFLOW.index("release_assets.py"), WORKFLOW.index("action-gh-release"))
        self.assertNotIn("Download checksums", WORKFLOW)


class Recovery(unittest.TestCase):
    def setUp(self):
        self.run = dict(id=42, status="completed", conclusion="failure", run_attempt=1,
                        path=".github/workflows/release.yml", html_url="run", event="workflow_dispatch",
                        head_branch="main")
        self.job = dict(name="Build (aarch64-apple-darwin)", id=99, conclusion="cancelled",
                        completed_at="2020-01-01T00:00:00Z")
        self.jobs = [dict(name="Prepare Release", conclusion="success"),
                     dict(name=f"Frontends ({TAG} @ {SHA})", conclusion="success"), self.job]
        self.message = "The job was not acquired by Runner of type hosted even after multiple attempts"
        self.latest = self.run.copy()
        self.posts = []
        mock = patch.object(recovery, "api", self.api)
        mock.start()
        self.addCleanup(mock.stop)

    def api(self, path, method="GET"):
        if method == "POST":
            self.posts.append(path)
            return {}
        return {
            "actions/runs/42": self.run,
            "actions/runs/42/jobs?filter=latest&per_page=100": {"jobs": self.jobs},
            "actions/workflows/release.yml/runs?per_page=1": {"workflow_runs": [self.latest]},
            f"commits/refs/tags/{TAG}": {"sha": SHA},
            "check-runs/99/annotations?per_page=100": [
                {"annotation_level": "failure", "message": self.message}],
        }[path]

    def test_runner_failure_with_cancelled_job_retries_only_that_job(self):
        recovery.recover("42", "auto", "", 1)
        self.assertEqual(self.posts, ["actions/jobs/99/rerun"])

    def test_no_retry_for_compile_auth_manual_cancel_or_stale_event(self):
        for message in ("compilation failed", "HTTP 403", "operation was canceled"):
            self.message = message
            recovery.recover("42", "auto", "", 1)
        self.message = "connection timed out"
        recovery.recover("42", "auto", "", 2)
        self.run["run_attempt"] = 4
        recovery.recover("42", "auto", "", 4)
        self.run.update(run_attempt=1, conclusion="cancelled")
        recovery.recover("42", "auto", "", 1)
        self.assertFalse(self.posts)

    def test_mixed_failures_require_manual_resume(self):
        self.jobs.append(dict(name="Build (other)", conclusion="failure", id=99))
        self.jobs.append(dict(name="Create Release", conclusion="failure", id=100))
        recovery.recover("42", "auto", "", 1)
        self.assertFalse(self.posts)
        recovery.recover("42", "resume", TAG, 0)
        self.assertEqual(self.posts, ["actions/runs/42/rerun-failed-jobs"])

    def test_publication_only_does_not_rerun_build(self):
        with self.assertRaises(ValueError):
            recovery.recover("42", "publish-only", TAG, 0)
        self.job["name"] = "Publish npm Packages"
        recovery.recover("42", "auto", "", 1)
        self.assertFalse(self.posts)
        recovery.recover("42", "publish-only", TAG, 0)
        self.assertEqual(self.posts, ["actions/jobs/99/rerun"])

    def test_reject_wrong_tag_moved_tag_superseded_run_or_failed_prepare(self):
        with self.assertRaises(ValueError):
            recovery.recover("42", "resume", "v1.2.2", 0)
        with patch.dict(self.jobs[1], name=f"Frontends ({TAG} @ {'b'*40})"):
            with self.assertRaises(ValueError):
                recovery.recover("42", "resume", TAG, 0)
        for values in ({"id": 43}, {"run_attempt": 2}, {"status": "in_progress"}):
            with patch.dict(self.latest, values), self.assertRaises(ValueError):
                recovery.recover("42", "resume", TAG, 0)
        self.jobs[0]["conclusion"] = "failure"
        with self.assertRaises(ValueError):
            recovery.recover("42", "resume", TAG, 0)
        self.assertFalse(self.posts)
