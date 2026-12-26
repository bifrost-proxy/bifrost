"""Regression checks for the CLI artifact dependency graph and fast-CI tiering."""
from pathlib import Path
import re
import unittest


ROOT = Path(__file__).resolve().parents[3]
WORKFLOW = (ROOT / ".github/workflows/ci.yml").read_text()
JOBS = dict(re.findall(r"^  ([\w-]+):\n(.*?)(?=^  \S|\Z)", WORKFLOW.split("\njobs:\n")[1],
                       re.MULTILINE | re.DOTALL))


def dependencies(job):
    match = re.search(r"^    needs: (.*)$", JOBS[job], re.MULTILINE)
    return set(match[1].strip("[]").split(", ")) if match else set()


class SchedulingTests(unittest.TestCase):
    def test_single_web_build_artifact_is_reused_by_downstream_rust_jobs(self):
        self.assertIn("build-web", JOBS)
        self.assertEqual(dependencies("build-web"), set())
        self.assertIn("name: web-dist", JOBS["build-web"])
        self.assertIn("path: web/dist", JOBS["build-web"])
        alias_anchors = {
            "build-macos-proxy-fixture": "steps: *macos-arm-cli-steps",
            "build-cli-windows-aarch64": "steps: *windows-cli-steps",
            "build-windows-upgrade-fixture": "steps: *windows-cli-steps",
        }
        for job in (
            "clippy",
            "test",
            "coverage",
            "build-linux-x86",
            "e2e-ui",
            "test-windows-tray",
            "release-contract",
            "build-cli-macos-aarch64",
            "build-macos-proxy-fixture",
            "build-cli-macos-x86_64",
            "build-cli-windows-x86_64",
            "build-cli-windows-aarch64",
            "build-windows-upgrade-fixture",
        ):
            with self.subTest(job=job):
                self.assertIn("build-web", dependencies(job))
                expected_steps = alias_anchors.get(job, "name: web-dist")
                self.assertIn(expected_steps, JOBS[job])
        for no_vite_job in ("clippy", "test", "build-linux-x86", "test-windows-tray"):
            with self.subTest(no_vite_job=no_vite_job):
                self.assertIn('SKIP_FRONTEND_BUILD: "1"', JOBS[no_vite_job])
                self.assertNotIn("pnpm/action-setup", JOBS[no_vite_job])

    def test_only_fixture_consumers_wait_for_test_builds(self):
        for fixture, consumer in (
            ("build-macos-proxy-fixture", "e2e-macos-proxy"),
            ("build-windows-upgrade-fixture", "e2e-windows-shell"),
        ):
            self.assertEqual(dependencies(fixture), {"build-web"})
            self.assertEqual([key for key in JOBS if fixture in dependencies(key)], [consumer])
        self.assertEqual(dependencies("e2e-windows-shell"),
                         {"build-cli-windows-x86_64", "build-windows-upgrade-fixture"})
        self.assertIn("upgrade: true", JOBS["build-windows-upgrade-fixture"])
        self.assertIn("steps: *windows-cli-steps", JOBS["build-windows-upgrade-fixture"])
        self.assertIn('BIFROST_VERSION="$target_version"', JOBS["build-cli-windows-x86_64"])
        self.assertIn("bifrost-upgrade-target-x86_64-pc-windows-msvc", JOBS["e2e-windows-shell"])

    def test_native_consumers_wait_only_for_matching_target(self):
        for arch in ("x86_64", "aarch64"):
            self.assertEqual(dependencies(f"bundle-desktop-macos-{arch}"),
                             {f"build-cli-macos-{arch}"})
            self.assertIn(f"target: {arch}-apple-darwin", JOBS[f"bundle-desktop-macos-{arch}"])
            for name in ("build-desktop-windows", "e2e-windows-runner"):
                self.assertEqual(dependencies(f"{name}-{arch}"), {f"build-cli-windows-{arch}"})
                self.assertIn(f"target: {arch}-pc-windows-msvc", JOBS[f"{name}-{arch}"])
        for name in ("e2e-macos-shell", "e2e-macos-runner"):
            self.assertEqual(dependencies(name), {"build-cli-macos-aarch64"})
        self.assertEqual(dependencies("e2e-windows-rules"), {"build-cli-windows-x86_64"})

    def test_platform_suites_keep_their_coverage_and_linux_sharding(self):
        self.assertNotIn("build-e2e", JOBS)
        self.assertIn("target/x86_64-unknown-linux-gnu/release/bifrost", JOBS["build-linux-x86"])
        self.assertIn("target/x86_64-unknown-linux-gnu/release/bifrost-e2e", JOBS["build-linux-x86"])
        for name in ("e2e-shell", "e2e-rules", "e2e-runner"):
            self.assertEqual(dependencies(name), {"build-linux-x86"})
            self.assertIn("name: bifrost-release-linux", JOBS[name])
        self.assertIn("name: bifrost-e2e-release-linux", JOBS["e2e-runner"])
        self.assertIn("shard: [1, 2, 3, 4]", JOBS["e2e-shell"])
        self.assertIn('BIFROST_E2E_SHARD_TOTAL: "4"', JOBS["e2e-shell"])
        self.assertIn("BIFROST_UI_TEST_PREBUILT_BINARY", JOBS["e2e-ui"])
        self.assertIn("--skip-build", JOBS["e2e-ui"])
        self.assertEqual(re.findall(r'rule_shard_index: "(\d+)"\s+rule_shard_total: "(\d+)"',
                                    JOBS["e2e-windows-rules"]), [("1", "2"), ("2", "2")])
        mac = JOBS["e2e-macos-runner"]
        for suite in ("rules", "runner"):
            self.assertIn(f"bash scripts/ci/run-e2e-{suite}.sh", mac)
            self.assertIn(f".e2e-reports/{suite}", mac)
            self.assertIn(f".bifrost-e2e-ci/{suite}", mac)
        for name in ("e2e-macos-runner", "e2e-runner"):
            self.assertIn("bash scripts/ci/run-e2e-runner.sh", JOBS[name])
        self.assertIn("tests.extend(skill_creator::get_all_tests())",
                      (ROOT / "crates/bifrost-e2e/src/tests/mod.rs").read_text())
        self.assertIn('"skill_creator_create_test_invoke_delete_import"',
                      (ROOT / "crates/bifrost-e2e/src/tests/skill_creator.rs").read_text())

    def test_heavy_cross_arch_and_release_jobs_tier_off_ordinary_prs(self):
        for job in (
            "build-linux-aarch64",
            "build-linux-armv7",
            "build-linux-musl-x86",
            "build-linux-musl-aarch64",
            "build-cli-windows-aarch64",
            "build-windows-upgrade-fixture",
            "bundle-desktop-macos-x86_64",
            "bundle-desktop-macos-aarch64",
        ):
            with self.subTest(job=job):
                body = JOBS[job]
                self.assertTrue(
                    "full_matrix == 'true'" in body or "ci:full-matrix" in body,
                    f"{job} should be tiered to main/workflow_dispatch/ci:full-matrix",
                )

    def test_no_case_insensitive_duplicate_env_keys(self):
        # GitHub Actions rejects workflows where an env: mapping defines two keys
        # differing only in case (e.g. NO_PROXY and no_proxy).
        for job, body in JOBS.items():
            for match in re.finditer(r"^( +)env:(?: &[\w-]+)?\n((?:\1  .*\n)+)", body, re.MULTILINE):
                seen = {}
                for line in match.group(2).splitlines():
                    key_match = re.match(r"^ +([A-Za-z_][A-Za-z0-9_]*)\s*:", line)
                    if not key_match:
                        continue
                    key = key_match.group(1)
                    lower = key.lower()
                    self.assertNotIn(
                        lower,
                        seen,
                        f"job {job} defines duplicate case-insensitive env keys: {seen.get(lower)} and {key}",
                    )
                    seen[lower] = key
