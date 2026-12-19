import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path[:0] = [str(ROOT / "src"), str(ROOT / "benchmarks")]

import windows_baseline as bench  # noqa: E402 -- test the selected source tree without installation
from powerdive import commands, instant  # noqa: E402


class BenchmarkTests(unittest.TestCase):
    def test_warmup_and_interpolation(self):
        samples = iter([999, 1, 3, 5])
        stats = bench.measure(lambda: {"x": next(samples)}, 1, 3)["x"]
        self.assertEqual(stats["median"], 3)
        self.assertAlmostEqual(stats["p95"], 4.8)
        self.assertEqual(bench.summarize([2]), {"median": 2, "p95": 2})

    def test_pacing_with_real_parser(self):
        now = 0

        def sleep(seconds):
            nonlocal now
            now += round(seconds * 1e9)

        self.assertEqual(
            bench.replay(commands, 5, lambda: now, sleep), {"first_command_ms": 5, "complete_ms": 20, "lead_ms": 15}
        )

    def test_local_components(self):
        self.assertEqual(set(bench.local(commands, instant, 2)), {"instant_us", "parse_and_map_us"})

    def test_comparison(self):
        old = dict(protocol=1, settings={}, environment={}, metrics={"x": {"median": 4, "p95": 0}})
        new = dict(old, metrics={"x": {"median": 3, "p95": 7}})
        self.assertEqual(bench.compare(new, old)["x"], {"median": -25, "p95": None})
        for key in ("protocol", "environment", "settings"):
            with self.assertRaisesRegex(ValueError, key):
                bench.compare(dict(new, **{key: "different"}), old)
