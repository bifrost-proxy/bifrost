import unittest

from load_check import check, expected
from load_io import pct


def sample(suite):
    return [
        {
            "label": label,
            "n": n,
            "ok": n,
            "errors": {},
            "size": size,
            "direction": direction,
            "mbps": 100,
            "seconds": 60 if direction == "paced" else 1,
            "max_ms": 1000,
            "udp_ok": 100,
            "udp_sent": 100,
            "udp_p99": 5,
        }
        for label, n, size, direction in [
            ("warmup", 1, 1 << 20, "down"),
            *expected(suite, 1),
            ("recovery", 1, 1 << 20, "down"),
        ]
    ]


class PressureGates(unittest.TestCase):
    def test_tail_and_failures_are_independent(self):
        rows = sample("bulk")
        self.assertFalse(check(rows, "bulk", 1, 9000))
        self.assertTrue(check(rows[:-1], "bulk", 1, 9000))
        rows[8]["ok"] = 13
        rows[6]["max_ms"] = 9760
        self.assertEqual(len(check(rows, "bulk", 1, 9000)), 2)
        self.assertIsNone(pct([], 0.99))
        self.assertEqual(pct([0.01] * 98 + [9.76], 0.99), 9760)

    def test_drop_and_recovery(self):
        rows = sample("soak")
        self.assertFalse(check(rows, "soak", 1, 9000))
        for received in (0, 94):
            rows[1]["udp_ok"] = received
            self.assertTrue(check(rows, "soak", 1, 9000))
        rows[1]["udp_sent"] = 0
        rows[1]["udp_ok"] = 0
        rows[2]["seconds"] = 2.1
        self.assertEqual(len(check(rows, "soak", 1, 9000)), 2)

    def test_slow_udp_with_perfect_delivery(self):
        rows = sample("soak")
        for latency in (None, 45):
            rows[1]["udp_p99"] = latency
            self.assertEqual(len(check(rows, "soak", 1, 9000)), 1)
        rows[1]["udp_p99"] = 30
        self.assertFalse(check(rows, "soak", 1, 9000))

    def test_second_client_stalls_despite_successful_transfers(self):
        rows = sample("multi")
        for delay in [None, 1000, 1067.2]:
            rows[1]["second"] = {"ok": 96, "udp_ok": 1, "p99": delay}
            self.assertTrue(check(rows, "multi", 1, 9000))

    def test_per_peer_and_payload_caps(self):
        rows = sample("multi")
        rows[1]["second"] = {"ok": 96, "udp_ok": 1, "p99": 1}
        rows[1]["peers"] = [{"queue_peak": 2048, "bytes_peak": 2048 * 1280}]
        self.assertFalse(check(rows, "multi", 1, 9000))
        rows[1]["peers"][0]["queue_peak"] += 1
        rows[1]["second"]["p99"] = 2001
        self.assertEqual(len(check(rows, "multi", 1, 9000)), 2)

    def test_fixed_port_reuse(self):
        rows = sample("reuse")
        self.assertFalse(check(rows, "reuse", 1, 9000))
        rows[2]["max_ms"] = 11180
        self.assertEqual(len(check(rows, "reuse", 1, 9000)), 1)

    def test_overload_checks_recovery_after_each_burst(self):
        rows = sample("overload")
        self.assertFalse(check(rows, "overload", 1, 9000))
        rows[2]["udp_ok"] = 0
        rows[3]["ok"] = 2680
        rows[4]["seconds"] = 20
        self.assertEqual(len(check(rows, "overload", 1, 9000)), 3)
