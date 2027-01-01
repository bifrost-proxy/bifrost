"""Synthetic regressions must fail even when runtime functionality is intact."""

import importlib.util
import unittest
from pathlib import Path

spec = importlib.util.spec_from_file_location(
    "sandbox_perf", Path(__file__).resolve().parents[1] / "sandbox_perf.py"
)
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)


class Gate(unittest.TestCase):
    def setUp(self):
        self.sample = {name: cap / 4 for name, cap in gate.LIMITS.items()}

    def test_first_run_and_history(self):
        self.assertEqual(gate.evaluate(self.sample, []), [])
        self.assertEqual(gate.evaluate(self.sample, [self.sample] * 5), [])

    def test_no_growth_is_valid(self):
        self.assertEqual(gate.evaluate(dict(self.sample, parent_growth_mib=0), []), [])

    def test_missing_zero_or_non_finite_fails_closed(self):
        for bad in [None, 0, -1, True, float("nan"), float("inf")]:
            with self.assertRaises(ValueError):
                gate.evaluate(dict(self.sample, ready_mib=bad), [])
        with self.assertRaises(ValueError):
            gate.evaluate({}, [])

    def test_ceiling_without_history(self):
        for key, limit in gate.LIMITS.items():
            with self.subTest(key=key):
                self.assertTrue(gate.evaluate({**self.sample, key: limit * 1.01}, []))

    def test_slower_than_fast_path(self):
        data = dict(self.sample, auto_0_p50_ms=0.2, process_0_p50_ms=0.8)
        self.assertTrue(any("paired" in reason for reason in gate.evaluate(data, [])))

    def test_slowdown_and_rss_regression_despite_one_noisy_main(self):
        data = dict(self.sample, startup_p50_ms=14, worker_0_mib=19)
        self.assertEqual(gate.evaluate(data, []), [])
        failures = gate.evaluate(data, [self.sample, data, self.sample])
        self.assertEqual(len(failures), 2)
        self.assertTrue(all("main limit" in reason for reason in failures))
