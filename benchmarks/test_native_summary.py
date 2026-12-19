import unittest

from summarize_native import METRICS, compare, summarize


def report(success=True):
    return {
        "protocol": "powerdive-native-components-v1",
        "label": "fixture",
        "source_commit": "test",
        "environment": {},
        "settings": {},
        "attempts": 1,
        "successes": int(success),
        "samples": [{"success": success, **dict.fromkeys(METRICS, 2.0)}],
    }


class NativeSummaryTests(unittest.TestCase):
    def test_failure_is_counted_and_blocks_comparison(self):
        self.assertEqual(summarize(report(False))["failures"], 1)
        with self.assertRaisesRegex(ValueError, "failed"):
            compare(report(), report(False))

    def test_matching_environment_and_valid_measurements(self):
        self.assertEqual(compare(report(), report())["median_change_percent_second_vs_first"]["total_ms"], 0)
        bad = report()
        bad["environment"] = {"cpu": "other"}
        with self.assertRaisesRegex(ValueError, "environment"):
            compare(report(), bad)
        for value in (True, float("nan"), -1):
            bad = report()
            bad["samples"][0]["total_ms"] = value
            with self.assertRaisesRegex(ValueError, "total_ms"):
                summarize(bad)

    def test_count_mismatch_is_rejected(self):
        bad = report()
        bad["attempts"] = 2
        with self.assertRaisesRegex(ValueError, "sample count"):
            summarize(bad)
