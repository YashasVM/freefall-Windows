import json
import tempfile
import unittest
from pathlib import Path

if __package__:
    from .compare_runs import load_runs, report
else:
    from compare_runs import load_runs, report


TRIAL = dict(
    system="A",
    platform="Windows",
    condition_id="lab",
    task_id="fixed_button",
    repeat=1,
    success=True,
    total_ms=100,
    first_action_ms=50,
)


class ComparisonTests(unittest.TestCase):
    def compare(self, *rows):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "trials.jsonl"
            path.write_text("\n".join(map(json.dumps, rows)), encoding="utf-8")
            return report(load_runs([path]))

    def test_invalid_records(self):
        for changes in [
            dict(total_ms=True),
            dict(total_ms=float("nan")),
            dict(first_action_ms=float("inf")),
            dict(total_ms=-1),
            dict(first_action_ms=0),
            dict(first_action_ms=101),
            dict(first_action_ms=None),
            dict(success=1),
            dict(timeout=True),
            dict(timeout="no"),
            dict(repeat=True),
            dict(repeat=0),
            dict(task_id="unknown"),
            dict(condition_id=" "),
        ]:
            with self.subTest(changes=changes), self.assertRaisesRegex(ValueError, "jsonl:1"):
                self.compare(TRIAL | changes)
        with self.assertRaisesRegex(ValueError, "duplicate trial"):
            self.compare(TRIAL, TRIAL)

    def test_incomparable(self):
        for changes in [dict(task_id="type_exact"), dict(repeat=2), dict(condition_id="other")]:
            result = self.compare(TRIAL, TRIAL | dict(system="B") | changes)
            self.assertIn("incomparable", result)
            self.assertNotIn("median total difference", result)

    def test_failures(self):
        failed = TRIAL | dict(success=False, first_action_ms=None, total_ms=15000, timeout=True)
        result = self.compare(
            TRIAL,
            failed | dict(repeat=2),
            failed | dict(system="B"),
            failed | dict(system="B", repeat=2, timeout=False),
        )
        self.assertIn("success=1/2 (50.0%)", result)
        self.assertIn("failures=2 (including timeouts=1) total_ms=n/a", result)
        self.assertIn("total_ms=100.00/100.00", result)
        self.assertIn("paired successes=0/2", result)
        self.assertIn("Nonstandard coverage", result)

    def test_matching_cross_platform(self):
        result = self.compare(TRIAL, TRIAL | dict(system="B", platform="macOS", total_ms=125))
        self.assertIn("cross-platform", result)
        self.assertIn("paired successes=1/1", result)
        self.assertIn("+25.00 ms", result)

    def test_percentiles(self):
        result = self.compare(*(TRIAL | dict(repeat=i, total_ms=100 * i) for i in range(1, 21)))
        self.assertIn("total_ms=1050.00/1900.00", result)


if __name__ == "__main__":
    unittest.main()
