#!/usr/bin/env python3
"""Loopback-only tests for the VPN benchmark's timing and failure accounting."""
import contextlib
import http.server
import json
import os
import socket
import threading
import unittest
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
from unittest.mock import patch

import benchmark_vpn_compare as bench
import benchmark_vpn_inspection as inspection


def sample(start, header, last):
    return dict(start_ns=start, headers_ns=start + header * 1000000,
                first_ns=start + header * 1000000 + 1000, last_ns=start + last * 1000000,
                verified_ns=start + last * 1000000 + 2000, closed_ns=start + last * 1000000 + 9000)


class PairedTimings(unittest.TestCase):
    def test_intervals_are_paired_before_percentiles(self):
        samples = [sample(1000, 1, 90), sample(2000, 80, 91)] * 50
        result = bench.summarize(samples, 2, .5)
        self.assertEqual(result["headers_to_last_p95_ms"], 89)
        self.assertEqual(result["body_p99_ms"], 88.999)
        self.assertEqual(result["verify_p50_ms"], .002)
        self.assertEqual(result["close_p95_ms"], .007)
        self.assertEqual(result["full_p95_ms"], 91.009)
        self.assertNotIn("samples", result)

    def test_all_errors(self):
        result = bench.summarize([dict(error="TimeoutError"), dict(error="EOFError")], 2, .5)
        self.assertEqual((result["timeouts"], result["failures"], result["mib_s"]), (1, 2, 0))
        self.assertIsNone(result["cpu_ms_per_mib"])
        self.assertIsNone(result["p95_ms"])

    def test_continue_after_timeout(self):
        def download(*args, timings):
            if timings["index"] == 1:
                raise TimeoutError("not for logs")
            timings.update(sample(timings["start_ns"], 1, 2))

        options = SimpleNamespace(count=4, workers=2, samples=True)
        with patch.object(bench, "download", download), patch.object(bench, "udp_losses", return_value=(0, 0, 0)), \
                patch.object(bench, "sample", return_value=(0, 0)):
            result = bench.measure(0, 0, 0, 0, options)
        self.assertEqual((result["successes"], result["timeouts"], result["failures"]), (3, 1, 1))
        self.assertEqual(result["warmup_failures"], 1)
        self.assertEqual(result["mib_s"], round(3 / result["elapsed_s"], 3))
        self.assertIsNone(result["p99_ms"])
        self.assertEqual([s["index"] for s in result["samples"]], list(range(4)))
        self.assertIn("closed_ns", result["samples"][1])
        self.assertNotIn("not for logs", str(result))

    def test_real_http_body_and_close(self):
        @contextlib.contextmanager
        def direct(port, target):
            with socket.create_connection((bench.HOST, target), timeout=5) as sock:
                yield sock, 0

        with http.server.ThreadingHTTPServer((bench.HOST, 0), bench.Origin) as server:
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                with patch.object(inspection, "socks", direct):
                    times = dict(start_ns=0)
                    inspection.download(0, server.server_port, "off", None, timings=times)
                    marks = [times[k] for k in ("headers_ns", "first_ns", "last_ns", "verified_ns")]
                    self.assertEqual(marks, sorted(marks))
                    self.assertGreater(inspection.download(0, server.server_port, "off", None), 0)
                    with patch.object(bench, "udp_losses", return_value=(0, 0, 0)), \
                            patch.object(bench, "sample", return_value=(0, 0)):
                        result = bench.measure(0, server.server_port, os.getpid(), 0,
                                               SimpleNamespace(workers=1, count=2, samples=True))
                    self.assertEqual(result["successes"], 2)
                    for row in result["samples"]:
                        self.assertGreaterEqual(row["closed_ns"], row["verified_ns"])
            finally:
                server.shutdown()
                thread.join()

    def test_empty_body_has_no_last_byte(self):
        class Empty(inspection.Origin):
            def do_GET(self):
                self.send_response(200)
                self.send_header("Content-Length", "0")
                self.end_headers()

        with http.server.ThreadingHTTPServer((bench.HOST, 0), Empty) as server:
            thread = threading.Thread(target=server.handle_request, daemon=True)
            thread.start()
            record = {}
            with socket.create_connection(server.server_address, timeout=5) as sock, \
                    patch.object(inspection, "socks", return_value=contextlib.nullcontext((sock, 0))):
                with self.assertRaises(EOFError):
                    inspection.download(0, server.server_port, "off", None, timings=record)
            thread.join(timeout=5)
            self.assertIn("headers_ns", record)
            self.assertNotIn("last_ns", record)

    @unittest.skipUnless(Path("/proc/self/stat").exists(), "Linux CLI")
    def test_cli_samples_and_exit_status(self):
        with patch("sys.argv", ["benchmark_vpn_compare.py", "--samples"]), \
                patch.object(bench, "compare", return_value=1) as compare:
            with self.assertRaisesRegex(SystemExit, "requests failed"):
                bench.main()
            self.assertTrue(compare.call_args.args[-1].samples)

    @unittest.skipUnless(Path("/proc/self/stat").exists(), "Linux CLI")
    def test_origin_backlog_tracks_requested_concurrency(self):
        listen = socket.socket.listen
        requested = []

        def record(sock, backlog):
            requested.append(backlog)
            return listen(sock, backlog)

        default = http.server.ThreadingHTTPServer.request_queue_size
        for workers in (1, default + 3):
            with self.subTest(workers=workers), patch.object(socket.socket, "listen", record), \
                    patch("sys.argv", ["benchmark_vpn_compare.py", "--workers", str(workers)]), \
                    patch.object(bench, "compare", return_value=0):
                bench.main()
                self.assertEqual(requested[-1], max(workers, default))
        self.assertEqual(http.server.ThreadingHTTPServer.request_queue_size, default)

    def test_compare_runs_remaining_rounds(self):
        options = SimpleNamespace(server=["candidate"], protocol=["tuic"], workers=1, count=1,
                                  managed_baseline=True, rounds=2)
        rounds = [dict(failures=1, warmup_failures=0), dict(failures=0, warmup_failures=0)]
        with TemporaryDirectory() as root, patch.dict(os.environ, SING_BOX_BIN="unused"), \
                patch.object(bench, "proxy", return_value=contextlib.nullcontext(0)), \
                patch.object(bench, "client", return_value=contextlib.nullcontext(0)), \
                patch.object(bench, "free_port", return_value=0), patch("builtins.print") as output, \
                patch.object(bench, "measure", side_effect=rounds):
            self.assertEqual(bench.compare(Path(root), 0, options), 1)
            self.assertEqual(output.call_count, 2)
            for call in output.call_args_list:
                self.assertEqual(json.loads(call.args[0])["origin_backlog"], bench.origin_backlog(1))


if __name__ == "__main__":
    unittest.main()
