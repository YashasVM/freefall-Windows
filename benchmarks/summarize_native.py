"""Validate and summarize real Windows component samples; no agent performance claims."""

import argparse
import json
import math
import statistics
from pathlib import Path

METRICS = ("capture_jpeg_ms", "uia_query_ms", "uia_insert_ms", "uia_invoke_ms", "fixture_feedback_ms", "total_ms")


def summarize(report):
    if report.get("protocol") != "powerdive-native-components-v1":
        raise ValueError("unsupported benchmark protocol")
    rows = report.get("samples")
    if not isinstance(rows, list) or not rows or len(rows) != report.get("attempts"):
        raise ValueError("sample count differs from attempts")
    for row in rows:
        if type(row.get("success")) is not bool:
            raise ValueError("success must be boolean")
        if row["success"]:
            for key in METRICS:
                value = row.get(key)
                if type(value) not in (int, float) or not math.isfinite(value) or value < 0:
                    raise ValueError(f"invalid {key}")
    passed = [row for row in rows if row["success"]]
    if len(passed) != report.get("successes"):
        raise ValueError("reported success count differs from samples")
    metrics = {}
    for key in METRICS:
        values = sorted(row[key] for row in passed)
        metrics[key] = {
            "median": statistics.median(values) if values else None,
            "p95": values[math.ceil(0.95 * len(values)) - 1] if values else None,
        }
    return {
        "label": report["label"],
        "source_commit": report["source_commit"],
        "successes": len(passed),
        "attempts": len(rows),
        "failures": len(rows) - len(passed),
        "latency_population": "successful warm samples only; nearest-rank p95",
        "metrics": metrics,
    }


def compare(first, second):
    for field in ("protocol", "settings", "environment"):
        if first[field] != second[field]:
            raise ValueError(f"incomparable {field}")
    a, b = summarize(first), summarize(second)
    if a["successes"] != a["attempts"] or b["successes"] != b["attempts"]:
        raise ValueError("latency comparison refused when any trial failed")
    return {
        "first": a["label"],
        "second": b["label"],
        "median_change_percent_second_vs_first": {
            key: (b["metrics"][key]["median"] / a["metrics"][key]["median"] - 1) * 100
            if a["metrics"][key]["median"]
            else None
            for key in METRICS
        },
        "scope": "native component timings, no model or full agent task",
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("files", nargs="+", type=Path)
    args = parser.parse_args()
    try:
        reports = [json.loads(path.read_text(encoding="utf-8-sig")) for path in args.files]
        output = {"reports": [summarize(report) for report in reports]}
        if len(reports) == 2:
            try:
                output["comparison"] = compare(*reports)
            except ValueError as error:
                output["comparison_unavailable"] = str(error)
        print(json.dumps(output, indent=2))
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
