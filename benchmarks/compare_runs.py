"""Summarize one or more UTF-8 JSONL files, one object per measured trial.

{"system":"port","task_id":"fixed_button","repeat":1,"success":true,"total_ms":850,"first_action_ms":420,"condition_id":"lab1","platform":"Windows","timeout":false}

Use a distinct system name per build. repeat is a positive integer. Times
are positive milliseconds. first_action_ms may be null only on failure
before input. Set timeout=true for deadlines (default false). Use platform
for OS and version, and condition_id as specified in tasks.json. Optional
environment metadata (e.g. hardware and model) is informational only.
"""

import argparse
import json
import math
import statistics
from collections import defaultdict
from itertools import combinations
from pathlib import Path

MANIFEST = json.loads(Path(__file__).with_name("tasks.json").read_text(encoding="utf-8"))
TASKS = {task["task_id"]: task for task in MANIFEST["tasks"]}


def validate(row):
    if not isinstance(row, dict):
        raise ValueError("expected a JSON object")
    for key in ("system", "task_id", "condition_id", "platform"):
        if not isinstance(row.get(key), str) or not row[key].strip():
            raise ValueError(f"expected nonempty {key}")
    if row["task_id"] not in TASKS:
        raise ValueError("unknown task_id")
    if type(row.get("repeat")) is not int or row["repeat"] < 1:
        raise ValueError("expected positive integer repeat")
    if type(row.get("success")) is not bool or type(row.get("timeout", False)) is not bool:
        raise ValueError("success and timeout must be booleans")
    if row.get("timeout") and row["success"]:
        raise ValueError("timeout cannot succeed")
    for key in ("total_ms", "first_action_ms"):
        value = row.get(key)
        if key == "first_action_ms" and key in row and value is None and not row["success"]:
            continue
        if type(value) not in (float, int) or not math.isfinite(value) or value <= 0:
            raise ValueError(f"expected finite positive {key}")
    if (row["first_action_ms"] or 0) > row["total_ms"]:
        raise ValueError("first action exceeds total time")


def load_runs(paths):
    groups = defaultdict(dict)
    for path in paths:
        with path.open(encoding="utf-8-sig") as stream:
            for number, line in enumerate(stream, 1):
                try:
                    row = json.loads(line)
                    validate(row)
                    trials = groups[row["system"], row["platform"], row["condition_id"]]
                    key = row["task_id"], row["repeat"]
                    if key in trials:
                        raise ValueError(f"duplicate trial {key}")
                    trials[key] = row
                except (ValueError, OverflowError) as error:
                    raise ValueError(f"{path}:{number}: {error}") from error
            if stream.tell() == 0:
                raise ValueError(f"{path}: empty file")
    if not groups:
        raise ValueError("no trials")
    return groups


def latency(rows, key):
    values = sorted(row[key] for row in rows)
    if not values:
        return "n/a"
    return f"{statistics.median(values):.2f}/{values[math.ceil(0.95 * len(values)) - 1]:.2f}"


def summary(rows):
    passed = [row for row in rows if row["success"]]
    timeouts = sum(row.get("timeout", False) for row in rows)
    return (
        f"success={len(passed)}/{len(rows)} ({len(passed) / len(rows):.1%}) "
        f"failures={len(rows) - len(passed)} (including timeouts={timeouts}) "
        f"total_ms={latency(passed, 'total_ms')} "
        f"first_action_ms={latency(passed, 'first_action_ms')}"
    )


def report(groups):
    lines = ["Successful trials only for latency (median/nearest-rank p95)."]
    expected = {(task, i) for task in TASKS for i in range(1, MANIFEST["protocol"]["repeats"] + 1)}
    names = {}
    for index, (group, trials) in enumerate(sorted(groups.items()), 1):
        system, platform, condition = group
        names[group] = f"#{index} {system} [{platform}]"
        lines.append(f"{names[group]} condition={condition}")
        if trials.keys() != expected:
            lines.append(
                f"  Nonstandard coverage: {len(expected - trials.keys())} missing, "
                f"{len(trials.keys() - expected)} extra. Denominators count recorded attempts."
            )
        lines.append("  all " + summary(trials.values()))
        for task in sorted({key[0] for key in trials}):
            rows = [row for (name, _), row in trials.items() if name == task]
            lines.append(f"  {task} {summary(rows)}")
    for a, b in combinations(sorted(groups), 2):
        label = f"{names[a]} vs {names[b]}"
        if a[1] != b[1]:
            label += " (cross-platform, OS effects included)"
        if a[2] != b[2]:
            result = "incomparable: different condition_id"
        elif groups[a].keys() != groups[b].keys():
            result = "incomparable: different tasks or repeats"
        else:
            pairs = [(x, groups[b][key]) for key, x in groups[a].items()]
            deltas = [y["total_ms"] - x["total_ms"] for x, y in pairs if x["success"] and y["success"]]
            delta = f"{statistics.median(deltas):+.2f} ms" if deltas else "n/a"
            result = (
                f"paired successes={len(deltas)}/{len(pairs)}, median total difference (second minus first)={delta}"
            )
        lines.append(f"{label}: {result}")
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("files", nargs="+", type=Path)
    try:
        print(report(load_runs(parser.parse_args().files)))
    except (OSError, ValueError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
