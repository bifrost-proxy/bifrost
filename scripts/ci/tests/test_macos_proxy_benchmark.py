"""Synthetic collector contract only: no native I/O, benchmark results or app startup."""
from __future__ import annotations

import contextlib
import hashlib
import io
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import ExitStack
from pathlib import Path
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location(
    "benchmark", Path(__file__).resolve().parents[1] / "macos_proxy_benchmark.py")
B = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(B)


def fixture(count, active=False):
    cfg = {"SOCKSEnable": 0, "Custom": ["preserved"]}
    if active:
        for protocol in ("HTTP", "HTTPS"):
            cfg.update({protocol + "Enable": 1, protocol + "Proxy": "127.0.0.1",
                        protocol + "Port": 18889})
    return {str(i): B.Service(f"service {i}", True, True, cfg.copy())
            for i in range(count)}, cfg.copy()


class BenchmarkTests(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        self.root = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        self.builds = {}
        for role in B.ROLES:
            binary = self.root / role
            binary.write_bytes(role.encode())
            binary.chmod(0o700)
            self.builds[role] = (binary, hashlib.sha1(role.encode()).hexdigest())
        stack.enter_context(patch.dict(os.environ, {"GITHUB_RUN_ID": "1234"}))
        stack.enter_context(patch.object(B.platform, "machine", return_value="arm64"))
        stack.enter_context(patch.object(B.platform, "mac_ver", return_value=("15.0", "", "")))
        self.guard = stack.enter_context(patch.object(B, "check_runner"))
        self.snapshot = stack.enter_context(patch.object(B, "snapshot", return_value=fixture(1)))
        self.membership = stack.enter_context(patch.object(B, "list_membership", side_effect=lambda: tuple(
            (s.name, s.enabled) for s in self.snapshot.return_value[0].values())))
        self.sequence = 0
        self.clock = 0
        stack.enter_context(patch.object(B.time, "monotonic_ns", side_effect=lambda: self.clock))

    def driver(self, binary, begin, confirm):
        self.sequence += 1
        start = self.snapshot.return_value
        self.snapshot.return_value = fixture(len(start[0]), True)
        begin()
        try:
            self.clock += 1_500_000_000
            confirm(18889)
        finally:
            self.snapshot.return_value = start
        return {"ui_us": 1_400_000, "cpu_us": 100, "prompt_windows_us": [[100, 500_100]],
                "subprocesses": 0 if binary.name == "candidate" else 5,
                "path": "batch-write" if binary.name == "candidate" else "legacy", "auth": "gui",
                "owned": True, "restored": True, "route_verified": True,
                "counter_source": "complete-process-tree-trace",
                "trace_sha256": hashlib.sha256(str(self.sequence).encode()).hexdigest()}

    def matrix(self, kind="desktop"):
        files = []
        for count in B.COUNTS:
            self.snapshot.return_value = fixture(count)
            path = self.root / str(count)
            files.append(path)
            if kind == "status":
                with patch.object(B, "status", return_value={
                        "wall_us": 10, "cpu_us": 8, "live_sha256": "a" * 64}):
                    B.collect(path, self.builds, count)
            else:
                B.collect(path, self.builds, count, kind=kind, auth="gui", driver=self.driver)
        return files

    def test_full_matrix_nearest_rank_and_separate_ui_and_effective_timing(self):
        files = self.matrix()
        summary = B.report(files)
        self.assertIs(summary["desktop_12_target_met"], True)
        target = summary["shards"][12]
        self.assertEqual(target["candidate"]["ui_net_us"]["p50"], 900_000)
        self.assertEqual(target["candidate"]["ready_net_us"]["p50"], 1_000_000)
        self.assertEqual(target["candidate"]["subprocesses"]["p95"], 0)
        self.assertEqual(target["main"]["subprocesses"]["p95"], 5)
        self.assertEqual(target["paths"], {"main": "legacy", "candidate": "batch-write"})
        self.assertEqual(B.percentiles(range(1, 31)), {"p50": 15, "p95": 29, "p99": 30})
        self.assertEqual(list(B.order(2)), [(1, "main"), (1, "candidate"),
                                           (2, "candidate"), (2, "main")])

    def test_ui_long_tail_can_fail_even_when_effective_proxy_is_fast(self):
        files = self.matrix()
        records = [json.loads(x) for x in files[2].read_text().splitlines()]
        for row in records[1:-1]:
            if row["role"] == "candidate" and row["round"] >= 29:
                row["sample"]["ui_us"] = 2_500_001
        files[2].write_text("".join(json.dumps(r) + "\n" for r in records))
        self.assertIs(B.report(files)["desktop_12_target_met"], False)

    def test_read_only_and_web_are_not_desktop(self):
        for kind in ("status", "web"):
            with self.subTest(kind=kind):
                files = self.matrix(kind)
                self.assertIsNone(B.report(files)["desktop_12_target_met"])
                for path in files:
                    path.unlink()

    def test_no_partial_report_after_failure_truncation_or_extra_rows(self):
        files = self.matrix()
        lines = files[3].read_text().splitlines()
        for bad in (lines[:-1], lines[:-2] + ['{"failed":"TimeoutError"}'],
                    lines + [lines[1]], [lines[0], lines[2], lines[1], *lines[3:]],
                    [*lines[:-1], '{"failed":true,"complete":true}']):
            files[3].write_text("\n".join(bad))
            with self.assertRaises(ValueError):
                B.report(files)
        with self.assertRaises(ValueError):
            B.report(files[:3])
        with self.assertRaises(ValueError):
            B.report([files[0], files[0]])

    def test_reject_mixed_sources_non_finite_counts_prompts_missing_metrics_or_reused_traces(self):
        files = self.matrix()
        lines = files[0].read_text().splitlines()
        for key, value in (("ui_us", 0), ("ui_us", None), ("subprocesses", False),
                           ("cpu_us", float("nan")), ("cpu_us", -1), ("auth", "sudo"),
                           ("prompt_windows_us", [[0, 100], [99, 105]]),
                           ("prompt_windows_us", [[0, 1_500_000]]),
                           ("restored", 1), ("owned", False), ("path", "unknown"),
                           ("route_verified", False), ("counter_source", "estimated"),
                           ("trace_sha256", json.loads(lines[2])["sample"]["trace_sha256"])):
            bad = json.loads(lines[1])
            bad["sample"][key] = value
            files[0].write_text("\n".join([lines[0], json.dumps(bad), *lines[2:]]))
            with self.subTest(key=key), self.assertRaises(ValueError):
                B.report(files)
        for key, value in (("rounds", 29), ("kind", "mock"), ("kind", "web"),
                           ("services", 5), ("main", json.loads(lines[0])["candidate"])):
            bad = json.loads(lines[0])
            bad[key] = value
            files[0].write_text("\n".join([json.dumps(bad), *lines[1:]]))
            with self.subTest(key=key), self.assertRaises(ValueError):
                B.report(files)

    def test_incomplete_late_cancel_rejects_all_completed_samples(self):
        def cancelled(*args):
            if self.sequence == 1:
                raise B.AuthorizationCancelled()
            return self.driver(*args)
        path = self.root / "cancel"
        with self.assertRaises(B.AuthorizationCancelled):
            B.collect(path, self.builds, 1, kind="desktop", auth="gui", driver=cancelled)
        footer = json.loads(path.read_text().splitlines()[-1])
        self.assertEqual((footer["completed_attempts"], footer["accepted"]), (1, 0))
        self.assertEqual((footer["cancelled"], footer["timeouts"]), (1, 0))

    def test_report_cli_is_not_green_for_status_or_bad_matrix(self):
        files = self.matrix("status")
        stream = io.StringIO()
        with patch.object(sys, "argv", ["bench", "report", *map(str, files)]), \
                contextlib.redirect_stdout(stream), contextlib.redirect_stderr(io.StringIO()):
            self.assertEqual(B.main(), 3)
            self.assertIsNone(json.loads(stream.getvalue())["desktop_12_target_met"])
            stream.seek(0)
            stream.truncate()
            files[0].write_text("")
            self.assertEqual(B.main(), 2)
            self.assertEqual(stream.getvalue(), "")

    def test_wrong_count_external_baseline_and_fixture_build_stop_before_driver(self):
        out = self.root / "raw"
        self.snapshot.return_value = fixture(1, True)
        with self.assertRaisesRegex(ValueError, "pre-existing"):
            B.collect(out, self.builds, 1, kind="desktop", auth="gui", driver=self.driver)
        self.snapshot.return_value = fixture(1)
        with self.assertRaisesRegex(ValueError, "count"):
            B.collect(out, self.builds, 4)
        self.builds["main"][0].write_bytes(b"BIFROST_PROXY_TEST_IO_CAPABILITY_V1")
        with self.assertRaisesRegex(ValueError, "fixture"):
            B.collect(out, self.builds, 1)
        self.assertFalse(out.exists())
        self.assertEqual(self.sequence, 0)

    def test_no_retries_or_success_samples_if_activation_unobserved_or_incomplete(self):
        def broken(binary, begin, confirm):
            begin()
            self.snapshot.return_value = (fixture(1, True)[0], fixture(1)[1])
            confirm(18889)
        for index, driver in enumerate((broken, lambda *_: {}, lambda *_: self.fail_attempt())):
            path = self.root / str(index)
            self.snapshot.return_value = fixture(1)
            with self.assertRaises((ValueError, TimeoutError)):
                B.collect(path, self.builds, 1, kind="desktop", auth="direct", driver=driver)
            records = [json.loads(line) for line in path.read_text().splitlines()]
            self.assertEqual(len(records), 2)
            self.assertIn("failed", records[-1])
            self.assertEqual(records[-1]["accepted"], 0)
            self.assertEqual(records[-1]["failed_attempts"], 1)
            self.assertEqual(records[-1]["timeouts"], int(index == 2))
            self.assertNotIn("sample", records[-1])

    @staticmethod
    def fail_attempt():
        raise TimeoutError("test only")

    def test_active_readback_requires_ids_effective_state_and_untouched_fields(self):
        old, _ = fixture(1)
        for change in ("ids", "effective", "unknown", "https", "protocol"):
            services, effective = fixture(1, True)
            if change == "ids":
                services["other"] = services.pop("0")
            elif change == "effective":
                effective["HTTPEnable"] = 0
            elif change == "unknown":
                services["0"].config.pop("Custom")
            elif change == "https":
                services["0"].config["HTTPSPort"] += 1
            else:
                services["0"] = services["0"]._replace(proxy_active=False)
            with self.subTest(change=change), self.assertRaises(ValueError):
                B.verify_active(services, effective, old, ("0",), 18889)

    def test_eight_sc_enabled_services_but_four_targets_in_legacy_order(self):
        before, effective = fixture(9)
        before["8"] = before["8"]._replace(enabled=False)
        roster = ((before["8"].name, False), *((before[str(i)].name, True) for i in (2, 0, 6, 4)))
        self.membership.side_effect = None
        self.membership.return_value = roster
        self.snapshot.return_value = before, effective
        target = B.eligible_ids(before, roster)
        self.assertEqual(target, ("2", "0", "6", "4"))
        self.assertEqual(sum(service.enabled for service in before.values()), 8)
        with patch.object(B, "status", return_value={"wall_us": 10, "cpu_us": 8,
                                                     "live_sha256": "a" * 64}):
            out = self.root / "native-roster"
            B.collect(out, self.builds, 4)
        header = json.loads(out.read_text().splitlines()[0])
        self.assertEqual(header["sc_service_count"], 9)
        self.assertEqual(header["ids_sha256"], B.fingerprint(target))

    def test_membership_reconciliation_fails_for_missing_disabled_mismatch_or_ambiguity(self):
        before, _ = fixture(2)
        for roster in ((("missing", True),), (("service 0", False), ("service 1", True)),
                       (("service 0", True), ("service 0", True))):
            with self.subTest(roster=roster), self.assertRaisesRegex(ValueError, "membership"):
                B.eligible_ids(before, roster)
        before["1"] = before["1"]._replace(name="service 0")
        with self.assertRaisesRegex(ValueError, "duplicate SystemConfiguration"):
            B.eligible_ids(before, (("service 0", True),))

    def test_membership_parser_preserves_exact_names_and_disabled_bit(self):
        prefix = b"An asterisk (*) denotes that a network service is disabled.\n"
        self.assertEqual(B.parse_membership(prefix + b" Wi-Fi \n*USB LAN\n"),
                         ((" Wi-Fi ", True), ("USB LAN", False)))
        for bad in (b"", b"A\n*A\n", b"A\n\n", b"A\0\n", b"** Error: deny\n",
                    b"Enabled?\n\xff\n", b"A" * 65536):
            with self.subTest(bad=bad[:25]), self.assertRaises(ValueError):
                B.parse_membership(prefix + bad)
        with self.assertRaises(ValueError):
            B.parse_membership(prefix + b"Wi-Fi\n", b"permission denied")

    def test_roster_change_after_attempt_aborts_without_successful_row(self):
        self.membership.side_effect = [(("service 0", True),), (("service 0", False),)]
        out = self.root / "changed"
        with patch.object(B, "status", return_value={"wall_us": 10, "cpu_us": 8,
                                                     "live_sha256": "a" * 64}), \
                self.assertRaisesRegex(ValueError, "membership changed"):
            B.collect(out, self.builds, 1)
        self.assertEqual(len(out.read_text().splitlines()), 2)
        self.assertEqual(json.loads(out.read_text().splitlines()[-1])["accepted"], 0)

    def test_unlisted_enabled_and_disabled_configs_must_not_drift_during_activation(self):
        before, _ = fixture(5)
        before["4"] = before["4"]._replace(enabled=False)
        activated, effective = fixture(5, True)
        targets = ("0", "1")
        clean = {k: activated[k] if k in targets else before[k] for k in before}
        B.verify_active(clean, effective, before, targets, 18889)
        for service_id in ("2", "4"):
            for config in ({"SOCKSEnable": False, "Custom": ["preserved"]},
                           activated[service_id].config):
                now = {**clean, service_id: clean[service_id]._replace(config=config)}
                with self.subTest(service_id=service_id, config=config), \
                        self.assertRaisesRegex(ValueError, "out-of-scope"):
                    B.verify_active(now, effective, before, targets, 18889)

    def test_fixture_rejects_empty_auth_hints_and_occupied_pac_even_on_unlisted_services(self):
        for key, value in (("HTTPProxyAuthenticated", 1), ("HTTPSProxyUser", ""),
                           ("HTTPProxyAuthType", ""), ("SOCKSPassword", ""),
                           ("ProxyAutoConfigEnable", 1), ("ProxyAutoDiscoveryEnable", 1)):
            before, effective = fixture(2)
            before["1"].config[key] = value
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, "pre-existing"):
                B.clean_fixture(before, effective, ("0",))
        before, effective = fixture(1)
        effective["__SCOPED__"] = {"en0": {"ProxyAutoConfigEnable": 1}}
        with self.assertRaisesRegex(ValueError, "pre-existing"):
            B.clean_fixture(before, effective, ("0",))

    @unittest.skipIf(sys.platform == "win32", "Darwin resource module unavailable")
    def test_status_refuses_zero_exit_without_readback(self):
        with patch.object(B.subprocess, "run", return_value=subprocess.CompletedProcess(
                [], 0, b"", b"Failed to get system proxy")) as run, self.assertRaises(ValueError):
            B.status(self.builds["main"][0])
        self.assertEqual(run.call_args.args[0][1:], ["--port", "18889", "system-proxy", "status"])
        self.assertEqual(run.call_args.kwargs["env"]["BIFROST_DISABLE_TRAY"], "1")
        self.assertEqual(run.call_args.kwargs["env"]["BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT"], "1")


class GuardTests(unittest.TestCase):
    def test_off_runner_refuses_before_any_snapshot_or_command(self):
        with patch.dict(os.environ, {}, clear=True), patch.object(B, "snapshot") as snapshot, \
                patch.object(B.subprocess, "run") as run, self.assertRaises(ValueError):
            B.collect(None, None, 1)
        snapshot.assert_not_called()
        run.assert_not_called()


if __name__ == "__main__":
    unittest.main()
