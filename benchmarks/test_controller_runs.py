import unittest

if __package__:
    from .controller_runs import latency, schedule, score, summarize
else:
    from controller_runs import latency, schedule, score, summarize


def row(*times, **overrides):
    return dict(dict(claimed=True, effects=[dict(ms=t, correct=True) for t in times],
                     wrong_target=False, interventions=0, model_calls=0, elapsed_ms=50), **overrides)


class ControllerRuns(unittest.TestCase):
    def test_false_success_and_duplicates(self):
        for attempt in (row(), row(10, wrong_target=True), row(10, 11, 12),
                        row(effects=[dict(ms=10, correct=False)])):
            result = score(attempt, 100)
            self.assertEqual(result["false_success"], 1)
            self.assertEqual(result["success"], 0)
        self.assertEqual(score(row(10, 11, 12), 100)["duplicates"], 2)
        self.assertEqual(score(row(claimed=False), 100)["false_success"], 0)

    def test_late_effect_and_controller_timeout(self):
        for attempt in (row(101), row(10, elapsed_ms=101)):
            result = score(attempt, 100)
            self.assertEqual(result["timeout"], 1)
            self.assertIsNone(result["latency_ms"])
        self.assertEqual(score(row(100), 100)["success"], 1)

    def test_matched_penalty(self):
        order = list(schedule(["a", "b"], 2))
        self.assertEqual([name for _, _, name in order[:4]], list("abba"))
        rows = [dict(scenario=s, pair=p, variant=v, **(row(10) if not p else
                row(claimed=False, interventions=1, model_calls=2))) for s, p, v in order]
        report = dict(variants={"a": 1, "b": 2}, rows=rows, runs=2, deadline_ms=100)
        group = summarize(report)["plain"]["a"]
        self.assertEqual(group["charged_mean_ms"], 55)
        self.assertEqual(group["charged_ms"]["p95"], 100)
        self.assertEqual(group["verified_ms"]["p95"], 10)
        self.assertEqual(group["interventions"], 1)
        self.assertEqual(group["model_calls"], 2)
        rows.pop()
        with self.assertRaises(ValueError):
            summarize(report)

    def test_nearest_rank(self):
        self.assertEqual(latency(list(range(1, 101)))["p95"], 95)
        self.assertIsNone(latency([]))
