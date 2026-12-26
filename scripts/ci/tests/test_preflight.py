"""Unit tests for fast local preflight guardrails and test-fast runner."""

from __future__ import annotations

import importlib.util
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[3]
CHECKS_PATH = ROOT / "scripts/ci/preflight_checks.py"
TEST_FAST_PATH = ROOT / "scripts/ci/test-fast.sh"
BASH = shutil.which("bash")

SPEC = importlib.util.spec_from_file_location("preflight_checks", CHECKS_PATH)
assert SPEC and SPEC.loader
preflight_checks = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(preflight_checks)


class PreflightChecksTests(unittest.TestCase):
    def test_bounded_module_rules_match_upgrade_e2e_and_pass_current_repo(self) -> None:
        rules = preflight_checks.parse_bounded_module_rules(
            ROOT / "e2e-tests/tests/test_upgrade_restart_e2e.sh"
        )
        self.assertGreaterEqual(len(rules), 20)
        rule_map = dict(rules)
        self.assertEqual(rule_map["crates/bifrost-cli/src/commands/upgrade.rs"], 1500)
        self.assertEqual(rule_map["desktop/src-tauri/src/tests.rs"], 1500)

        checked, violations = preflight_checks.check_bounded_modules(ROOT)
        self.assertEqual(checked, len(rules))
        self.assertEqual(violations, [])

    def test_bounded_module_check_detects_over_limit_file(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp)
            e2e = repo / "e2e-tests/tests/test_upgrade_restart_e2e.sh"
            e2e.parent.mkdir(parents=True)
            lines = ["test_upgrade_review_feedback_contracts() {\n"]
            for idx in range(16):
                rel = f"crates/demo/src/mod_{idx}.rs"
                src = repo / rel
                src.parent.mkdir(parents=True, exist_ok=True)
                src.write_text("fn ok() {}\n" * (1501 if idx == 0 else 10), encoding="utf-8")
                lines.append(f'    local mod_{idx}="${{PROJECT_DIR}}/{rel}"\n')
            checks = " && ".join(
                f'[ "$(wc -l <"$mod_{idx}")" -le 1500 ]' for idx in range(16)
            )
            lines.append(f"    if {checks}; then\n        true\n    fi\n}}\n")
            e2e.write_text("".join(lines), encoding="utf-8")

            checked, violations = preflight_checks.check_bounded_modules(repo)
            self.assertEqual(checked, 16)
            self.assertEqual(len(violations), 1)
            self.assertIn("crates/demo/src/mod_0.rs: 1501 lines exceeds <= 1500", violations[0])

    def test_windows_pitfall_catches_hardcoded_tmp_in_cross_platform_tests(self) -> None:
        source = """
pub fn prod_code() -> &'static str {
    "/tmp/ignored-in-non-test-production-code"
}

#[cfg(test)]
mod tests {
    #[test]
    fn bad_cross_platform_path() {
        let p = std::path::Path::new("/tmp/bifrost-bad");
        assert!(p.is_absolute());
    }

    #[cfg(unix)]
    #[test]
    fn ok_unix_only_path() {
        let p = std::path::Path::new("/tmp/bifrost-unix-only");
        assert!(p.is_absolute());
    }

    #[test]
    fn ok_url_and_comment_and_opt_out() {
        // Path::new("/tmp/comment-only")
        let url = "https://example.com/tmp/ok";
        let mock = "/tmp/intentional-mock"; // windows-pitfall-ok
        assert!(!url.is_empty() && !mock.is_empty());
    }
}
"""
        violations = preflight_checks.scan_rust_file_for_windows_pitfalls(
            "crates/demo/src/lib.rs", source
        )
        self.assertEqual(len(violations), 1)
        self.assertIn('"/tmp/bifrost-bad"', violations[0])
        self.assertIn("crates/demo/src/lib.rs:10:", violations[0])

    def test_windows_pitfall_scans_dedicated_test_file_and_respects_not_windows_cfg(
        self,
    ) -> None:
        source = """
#[test]
fn broken_on_windows() {
    let raw = r#"/tmp/raw-path"#;
    assert!(!raw.is_empty());
}

#[cfg(not(windows))]
#[test]
fn allowed_non_windows() {
    let unix_only = "/tmp/non-windows-ok";
    assert!(!unix_only.is_empty());
}
"""
        violations = preflight_checks.scan_rust_file_for_windows_pitfalls(
            "crates/demo/src/feature_tests.rs", source
        )
        self.assertEqual(len(violations), 1)
        self.assertIn("raw-path", violations[0])

    def test_windows_pitfall_still_flags_any_unix_windows_cfg(self) -> None:
        source = """
#[cfg(any(unix, windows))]
#[test]
fn runs_on_windows_too() {
    let p = "/tmp/breaks-windows";
    assert!(!p.is_empty());
}
"""
        violations = preflight_checks.scan_rust_file_for_windows_pitfalls(
            "crates/demo/src/lib.rs", source
        )
        self.assertEqual(len(violations), 1)
        self.assertIn("breaks-windows", violations[0])

    def test_windows_pitfall_only_lines_ignores_preexisting_untouched_lines(self) -> None:
        source = """
#[cfg(test)]
mod tests {
    #[test]
    fn old_test() {
        let legacy = "/tmp/preexisting-line";
        assert!(!legacy.is_empty());
    }

    #[test]
    fn new_test() {
        let fresh = "/tmp/newly-added-line";
        assert!(!fresh.is_empty());
    }
}
"""
        violations = preflight_checks.scan_rust_file_for_windows_pitfalls(
            "crates/demo/src/lib.rs", source, only_lines={11, 12, 13}
        )
        self.assertEqual(len(violations), 1)
        self.assertIn("newly-added-line", violations[0])

    @unittest.skipUnless(BASH, "bash is required")
    def test_test_fast_dry_run_sanitizes_env_and_respects_nextest_fallback(self) -> None:
        env = dict(os.environ)
        env.pop("SKIP_FRONTEND_BUILD", None)
        env.update(
            {
                "HTTP_PROXY": "http://127.0.0.1:9900",
                "HTTPS_PROXY": "http://127.0.0.1:9900",
                "BIFROST_TEST_FAST_NO_NEXTEST": "1",
                # Pin base ref to HEAD so PRs that modify web/ still deterministically
                # exercise the unchanged-web default SKIP_FRONTEND_BUILD=1 path.
                "TEST_FAST_BASE_REF": "HEAD",
            }
        )
        # The real checkout may be a PR that changes web/. Exercise both
        # states in an isolated repository so the assertion is deterministic.
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            runner = root / "scripts/ci/test-fast.sh"
            runner.parent.mkdir(parents=True)
            shutil.copyfile(TEST_FAST_PATH, runner)
            subprocess.run(["git", "init", "-q"], cwd=root, check=True)
            subprocess.run(
                [
                    "git", "-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                    "-c", "commit.gpgsign=false", "commit", "-qm", "base", "--allow-empty",
                ],
                cwd=root,
                check=True,
            )

            def dry_run() -> subprocess.CompletedProcess[str]:
                return subprocess.run(
                    [BASH, str(runner), "--dry-run", "-p", "bifrost-core"],
                    cwd=root,
                    env=env,
                    text=True,
                    capture_output=True,
                    check=True,
                )

            result = dry_run()
            self.assertIn("SKIP_FRONTEND_BUILD=1", result.stdout)
            (root / "web").mkdir()
            (root / "web/index.ts").write_text("export {};", encoding="utf-8")
            self.assertIn("SKIP_FRONTEND_BUILD=<unset>", dry_run().stdout)
        self.assertIn("NO_PROXY=*", result.stdout)
        self.assertIn("cargo test -p bifrost-core", result.stdout)

    def test_coverage_scripts_unset_rustc_wrapper_and_proxies(self) -> None:
        for script_rel in (
            "scripts/ci/coverage-crate.sh",
            "scripts/ci/coverage-all.sh",
            "scripts/ci/coverage.sh",
            "scripts/ci/coverage-e2e.sh",
        ):
            text = (ROOT / script_rel).read_text(encoding="utf-8")
            self.assertIn("unset RUSTC_WRAPPER CARGO_BUILD_RUSTC_WRAPPER", text, script_rel)
            self.assertIn("unset HTTP_PROXY HTTPS_PROXY ALL_PROXY", text, script_rel)
        local_ci = (ROOT / "scripts/ci/local-ci.sh").read_text(encoding="utf-8")
        self.assertIn("unset HTTP_PROXY HTTPS_PROXY ALL_PROXY", local_ci)
        self.assertIn("NO_PROXY='*'", local_ci)


if __name__ == "__main__":
    unittest.main()
