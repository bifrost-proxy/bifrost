"""Regression checks for the CLI artifact dependency graph in CI."""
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
    def test_only_fixture_consumers_wait_for_test_builds(self):
        for fixture, consumer in (
            ("build-macos-proxy-fixture", "e2e-macos-proxy"),
            ("build-windows-upgrade-fixture", "e2e-windows-shell"),
        ):
            self.assertEqual(dependencies(fixture), set())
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

    def test_platform_suites_keep_their_coverage(self):
        self.assertNotIn("build-e2e", JOBS)
        self.assertIn("target/x86_64-unknown-linux-gnu/release/bifrost", JOBS["build-linux-x86"])
        for name in ("e2e-shell", "e2e-rules"):
            self.assertEqual(dependencies(name), {"build-linux-x86"})
            self.assertIn("name: bifrost-release-linux", JOBS[name])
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
