"""Exercise the launcher without network access, a hypervisor or GitHub credentials."""

from pathlib import Path
import os
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / "macos-release-runner.sh"


class Runner(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        for tool, body in {
            "uname": 'echo "Darwin arm64"',
            "uuidgen": 'echo abcdef',
            "gh": 'echo gh >>"$LOG"; [[ -z "${DENIED:-}" ]] || exit 1; echo synthetic-registration',
            "tart": r"""
                echo "tart $1 $2" >>"$LOG"
                [[ -z "${GH_TOKEN:-}${GITHUB_TOKEN:-}" ]] || exit 21
                case "$1" in
                  clone) [[ -z "${FAIL_CLONE:-}" ]] || exit 22 ;;
                  run) echo "$*" >>"$LOG"; sleep 0.2 ;;
                  exec)
                    if [[ "$2" = -i ]]; then
                      [[ "$*" != *synthetic-registration* ]] || exit 23
                      [[ "$(cat)" = synthetic-registration ]] || exit 24
                      [[ "$*" = *--ephemeral* && "$*" = *bifrost-release* ]] || exit 25
                      echo configured >>"$LOG"
                    elif [[ "$*" = *Runner.Listener* && -n "${FAIL_CHECK:-}" ]]; then
                      exit 26
                    fi ;;
                esac
            """,
        }.items():
            path = self.root / tool
            path.write_text("#!/bin/bash\n" + body + "\nexit 0\n")
            path.chmod(0o755)

    def launch(self, mode, **env):
        log = self.root / "calls"
        result = subprocess.run(
            ["bash", str(SCRIPT), mode], timeout=10, capture_output=True, text=True,
            env={"PATH": str(self.root) + ":/usr/bin:/bin", "HOME": str(self.root),
                 "LOG": str(log), "GH_TOKEN": "synthetic-host", **env},
        )
        calls = log.read_text() if log.exists() else ""
        self.assertNotIn("synthetic-", result.stdout + result.stderr + calls)
        return result, calls

    def test_base_image_needs_only_macos_sdk_and_command_line_tools(self):
        script = SCRIPT.read_text()
        self.assertIn("ghcr.io/cirruslabs/macos-sequoia-base:latest", script)
        self.assertNotIn("macos-sequoia-xcode", script)
        self.assertNotIn("xcodebuild", script)
        self.assertIn("xcrun --sdk macosx --show-sdk-path", script)
        self.assertIn('xcrun clang -arch "$arch"', script)

    def test_check_does_not_register_or_share_host_data(self):
        result, calls = self.launch("check")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("gh\n", calls)
        self.assertNotIn("configured", calls)
        self.assertIn("--no-clipboard", calls)
        self.assertNotIn("--dir", calls)
        self.assertIn("tart delete bifrost-release-", calls)

    def test_start_registers_once_and_cleans_up(self):
        result, calls = self.launch("start")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(calls.count("configured"), 1)
        self.assertIn("tart stop bifrost-release-", calls)
        self.assertNotIn("tart delete bifrost-macos-base", calls)

    def test_no_registration_on_preflight_failure(self):
        result, calls = self.launch("start", FAIL_CHECK="yes")
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("gh\n", calls)
        self.assertIn("tart delete bifrost-release-", calls)

    def test_registration_denied_cleans_up_and_offers_manual_mode(self):
        result, calls = self.launch("start", DENIED="1")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("manual", result.stderr)
        self.assertNotIn("configured", calls)
        self.assertIn("tart delete bifrost-release-", calls)

    def test_no_cleanup_of_an_existing_clone_or_unknown_mode(self):
        for mode in ("start", "invalid"):
            result, calls = self.launch(mode, FAIL_CLONE="yes")
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn("tart delete", calls)
            self.assertNotIn("gh\n", calls)


if __name__ == "__main__":
    unittest.main()
