import hashlib
import json
import os
import textwrap
from pathlib import Path
import re
import subprocess
import sys
import tarfile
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
MAC_JOB = WORKFLOW.split("\n  build-macos:\n")[1].split("\n  release:\n")[0]
UNIX_PACKAGE = HERE / "package-release-unix.sh"


class MacRunner(unittest.TestCase):
    def route(self, event, ref, choice, success=True):
        # Execute the actual prepare step, including its validation before the tag push.
        step = WORKFLOW.split("        id: macos_runner\n", 1)[1].split("\n      - ", 1)[0]
        script = textwrap.dedent(step.split("        run: |\n", 1)[1])
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp, "output")
            result = subprocess.run(
                ["bash", "-euc", script],
                env={**os.environ, "GITHUB_EVENT_NAME": event, "GITHUB_REF": ref,
                     "MACOS_RUNNER": choice, "GITHUB_OUTPUT": str(output),
                     "GITHUB_STEP_SUMMARY": str(Path(tmp, "summary"))},
                capture_output=True, text=True,
            )
            if not success:
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse(output.exists())
                return
            self.assertEqual(result.returncode, 0, result.stderr)
            key, labels = output.read_text().strip().split("=", 1)
            self.assertEqual(key, "labels")
            return json.loads(labels)

    def test_dispatch_and_tag_defaults(self):
        for choice in ("", "github-hosted"):
            self.assertEqual(self.route("workflow_dispatch", "refs/heads/main", choice), ["macos-15"])
        self.assertEqual(self.route("push", "refs/tags/v1.2.3", "self-hosted"), ["macos-15"])

    def test_explicit_main_only_with_fixed_labels(self):
        self.assertEqual(self.route("workflow_dispatch", "refs/heads/main", "self-hosted"),
                         ["self-hosted", "macOS", "ARM64", "bifrost-release"])
        for ref in ("refs/heads/feature", "refs/tags/v1.0.0"):
            self.route("workflow_dispatch", ref, "self-hosted", False)
        self.route("workflow_dispatch", "refs/heads/main", '["malicious"]', False)

    def test_dispatch_links_only_to_macos_and_does_not_persist_credentials(self):
        self.assertRegex(WORKFLOW, r"macos_runner:\n +description: [^\n]+\n +required: false\n +default: github-hosted\n +type: choice\n +options:\n +- github-hosted\n +- self-hosted")
        self.assertIn("MACOS_RUNNER: ${{ inputs.macos_runner }}", WORKFLOW)
        self.assertIn("macos_labels: ${{ steps.macos_runner.outputs.labels }}", WORKFLOW)
        self.assertLess(WORKFLOW.index("id: macos_runner"), WORKFLOW.index("Calculate version"))
        self.assertIn("persist-credentials: false", MAC_JOB)
        self.assertNotIn("rustup default", MAC_JOB)
        self.assertIn("RUSTUP_TOOLCHAIN: stable", MAC_JOB)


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
        self.assertCountEqual(targets, assets.LINUX + assets.WINDOWS)
        self.assertCountEqual(re.findall(r"target: (\S+)\n +bundle_ext:", WORKFLOW), assets.WINDOWS)
        self.assertEqual(WORKFLOW.split("\n  build-macos:")[0].count("cargo build -p bifrost-cli"), 1)
        self.assertEqual(MAC_JOB.count("cargo build -p bifrost-cli"), 1)
        self.assertEqual(WORKFLOW.count("pnpm run build:desktop:vite"), 1)
        self.assertIn("node scripts/prepare-tauri-sidecar.mjs release", WORKFLOW)
        self.assertIn("git push --atomic", WORKFLOW)
        self.assertLess(WORKFLOW.index("release_assets.py"), WORKFLOW.index("action-gh-release"))
        self.assertNotIn("Download checksums", WORKFLOW)

    def test_macos_targets_share_one_runner_and_upload_separate_artifacts(self):
        self.assertEqual(WORKFLOW.count("runs-on: ${{ fromJSON(needs.prepare.outputs.macos_labels) }}"), 1)
        self.assertNotIn("matrix:", MAC_JOB)
        self.assertIn("needs: [prepare, frontends]", MAC_JOB)
        self.assertIn("needs: [prepare, build, build-macos]", WORKFLOW)
        self.assertEqual(re.findall(r"^ +TARGET: (\S+)$", MAC_JOB, re.M), list(assets.MAC))
        self.assertIn('target="x86_64-apple-darwin,aarch64-apple-darwin"', MAC_JOB)
        intel, arm = MAC_JOB.split("- name: Build and package macOS Apple Silicon")
        self.assertIn("TARGET: x86_64-apple-darwin\n        run: &build-macos-target |", intel)
        self.assertIn("TARGET: aarch64-apple-darwin\n        run: *build-macos-target", arm)
        self.assertIn('node scripts/prepare-tauri-sidecar.mjs release "${TARGET}"', intel)
        self.assertIn('bash scripts/validate-macos-desktop-architectures.sh "${APP_PATH}" "${TARGET}"', intel)
        for target, section in zip(assets.MAC, (intel, arm)):
            self.assertEqual(section.count("actions/upload-artifact@"), 2)
            self.assertEqual(section.count("overwrite: true"), 2)
            for kind in ("cli", "desktop"):
                artifact = f"{kind}-{target}"
                self.assertIn(f"name: {artifact}\n          path: dist/{artifact}/", section)

    def test_unix_archives_do_not_mix_targets_or_upload_staging_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            for target in (assets.LINUX[0], *assets.MAC):
                binary = Path(tmp, "target", target, "release", "bifrost")
                binary.parent.mkdir(parents=True)
                binary.write_text(target)
                args = ["bash", str(UNIX_PACKAGE), TAG[1:], target]
                if target in assets.MAC:
                    args.append(f"dist/cli-{target}")
                subprocess.run(args, cwd=tmp, check=True)
            for target in (assets.LINUX[0], *assets.MAC):
                directory = Path(tmp, "dist", f"cli-{target}" if target in assets.MAC else "")
                base = f"bifrost-{TAG}-{target}"
                files = list(directory.iterdir() if target in assets.MAC else directory.glob("bifrost-*"))
                self.assertCountEqual([p.name for p in files], [base + ".tar.gz", base + ".tar.xz"])
                for file in files:
                    with tarfile.open(file) as archive:
                        self.assertEqual(archive.extractfile(base + "/bifrost").read(), target.encode())

    def test_missing_cli_stops_packaging(self):
        with tempfile.TemporaryDirectory() as tmp:
            result = subprocess.run(
                ["bash", str(UNIX_PACKAGE), TAG[1:], assets.MAC[0]],
                cwd=tmp, capture_output=True,
            )
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse(list(Path(tmp, "dist").glob("*")))

    def test_macos_bundles_package_dedicated_helper_before_signing(self):
        ci = (HERE.parents[1] / ".github/workflows/ci.yml").read_text()
        for workflow, target in ((MAC_JOB, "${TARGET}"), (ci, "${{ matrix.target }}")):
            build = workflow.index("-p bifrost-automation --bin bifrost-cua-helper")
            package = workflow.index(f'bash scripts/package-cua-helper-app.sh "target/{target}/release/bifrost-cua-helper"')
            sign = workflow.index("bash scripts/resign-macos-app.sh")
            validate = workflow.index("bash scripts/validate-macos-desktop-architectures.sh")
            self.assertLess(build, package)
            self.assertLess(package, sign)
            self.assertLess(sign, validate)

    def test_release_phase1_speedup_contracts(self):
        # 1) x86_64-apple-darwin cross-compiles on Apple Silicon macos-15 (no slow macos-15-intel).
        self.assertNotIn("macos-15-intel", WORKFLOW)
        self.assertIn("runs-on: ${{ fromJSON(needs.prepare.outputs.macos_labels) }}", MAC_JOB)
        self.assertIn("TARGET: x86_64-apple-darwin", MAC_JOB)
        self.assertIn("bash scripts/validate-macos-desktop-architectures.sh", WORKFLOW)

        # 2) prepare job has actions: write and tolerant CI slot reclamation + stale PR cache pruning.
        prepare_section = WORKFLOW.split("\n  frontends:\n")[0]
        self.assertIn("actions: write", prepare_section)
        self.assertIn("actions/workflows/ci.yml/runs?branch=main", prepare_section)
        self.assertNotIn("actions/workflows/release.yml/runs", prepare_section)
        self.assertIn("actions/caches?per_page=100", prepare_section)
        self.assertIn('ref == "refs/heads/main" or ref.startswith("refs/tags/")', prepare_section)

        # 3) Desktop builds share CARGO_TARGET_DIR with CLI and every bundle lookup uses target/ (not desktop/src-tauri/target).
        self.assertEqual(
            WORKFLOW.count("CARGO_TARGET_DIR: ${{ github.workspace }}/target"),
            2,
        )
        self.assertNotIn("desktop/src-tauri/target", WORKFLOW)
        self.assertIn('${BUNDLE_DIR}/macos/Bifrost.app', MAC_JOB)
        self.assertIn('target/${TARGET}/release/bundle', WORKFLOW)
        self.assertIn('target/$TARGET/release/bundle', WORKFLOW)
        sidecar_script = (HERE.parents[1] / "scripts/prepare-tauri-sidecar.mjs").read_text()
        self.assertIn("CARGO_TARGET_DIR", sidecar_script)

        # 4) Fine-grained [profile.release] overrides + Windows release rust-lld & Defender exclusions.
        cargo_toml = (HERE.parents[1] / "Cargo.toml").read_text()
        self.assertIn("[profile.release.package.bifrost-admin]", cargo_toml)
        self.assertIn("[profile.release.package.bifrost-cli]", cargo_toml)
        self.assertNotIn("[profile.release.package.bifrost-proxy]", cargo_toml)
        self.assertIn("Add-MpPreference -ExclusionPath", WORKFLOW)
        self.assertIn("-C linker=rust-lld -C linker-flavor=lld-link -C link-arg=/STACK:8388608", WORKFLOW)
        self.assertNotIn("ci-release", WORKFLOW)



    def test_release_phase2_speedup_contracts(self):
        # 1) Root and desktop [profile.release] stay aligned with lto = "off" and control-plane opt-level = "z".
        cargo_toml = (HERE.parents[1] / "Cargo.toml").read_text()
        desktop_toml = (HERE.parents[1] / "desktop/src-tauri/Cargo.toml").read_text()
        self.assertIn('lto = "off"', cargo_toml)
        self.assertIn('strip = "symbols"', cargo_toml)
        self.assertIn("[profile.release.package.bifrost-automation]", cargo_toml)
        for pkg in ("bifrost-admin", "bifrost-cli", "bifrost-automation"):
            self.assertRegex(
                cargo_toml,
                rf"\[profile\.release\.package\.{re.escape(pkg)}\](?:\n#[^\n]*)*\nopt-level = \"z\"",
            )
        for hot_pkg in ("bifrost-proxy", "bifrost-core", "bifrost-tls", "bifrost-storage"):
            self.assertNotIn(f"[profile.release.package.{hot_pkg}]", cargo_toml)

        self.assertIn("[profile.release]", desktop_toml)
        self.assertIn('strip = "symbols"', desktop_toml)
        self.assertIn('lto = "off"', desktop_toml)
        self.assertIn("[profile.release.package.bifrost-desktop]", desktop_toml)
        self.assertIn('reqwest = { version = "0.12", default-features = false', desktop_toml)
        self.assertIn('"rustls-tls"', desktop_toml)

        # 2) Windows desktop bundle builds MSI only (skipping unused NSIS makensis).
        self.assertIn(
            "pnpm exec tauri build --config desktop/src-tauri/tauri.conf.json --target ${{ matrix.target }} --bundles msi",
            WORKFLOW,
        )

        # 3) Frontends run tsc -b once then build web and desktop Vite bundles in parallel.
        frontends_section = WORKFLOW.split("\n  frontends:\n")[1].split("\n  build:\n")[0]
        self.assertEqual(frontends_section.count("pnpm exec tsc -b"), 1)
        self.assertIn("pnpm run build:vite &", frontends_section)
        self.assertIn("pnpm run build:desktop:vite &", frontends_section)
        web_pkg = (HERE.parents[1] / "web/package.json").read_text()
        self.assertIn('"build:vite":', web_pkg)
        self.assertIn('"build:desktop:vite":', web_pkg)

        # 4) Cache hygiene: explicit CARGO_INCREMENTAL=0, single root rust-cache target, 4 GiB pruning.
        self.assertIn('CARGO_INCREMENTAL: "0"', WORKFLOW)
        self.assertNotIn("desktop/src-tauri ->", WORKFLOW)
        prepare_section = WORKFLOW.split("\n  frontends:\n")[0]
        self.assertIn("target_bytes = 4 * 1024 * 1024 * 1024", prepare_section)
        self.assertIn("for page in range(1, 6):", prepare_section)

        # 5) Unix packaging uses multi-threaded xz -T0 in parallel with tar.gz.
        self.assertEqual(WORKFLOW.count("bash scripts/ci/package-release-unix.sh"), 2)
        self.assertIn("xz -T0 -c >", UNIX_PACKAGE.read_text())

        # 6) npm publish uses bounded parallel workers for platform packages before main package.
        npm_publish_ci = (HERE.parents[1] / "scripts/npm-publish.mjs").read_text().split("async function publishCI()")[1]
        self.assertIn("runWithConcurrency(PLATFORMS", npm_publish_ci)
        self.assertLess(npm_publish_ci.index("runWithConcurrency(PLATFORMS"), npm_publish_ci.index("Publishing main package"))


class Recovery(unittest.TestCase):
    def setUp(self):
        self.run = dict(id=42, status="completed", conclusion="failure", run_attempt=1,
                        path=".github/workflows/release.yml", html_url="run", event="workflow_dispatch",
                        head_branch="main")
        self.job = dict(name=MAC_JOB.split("name: ", 1)[1].splitlines()[0], id=99, conclusion="cancelled",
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
