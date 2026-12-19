"""Offline Powerdive component timings. See README.md for scope and units."""

import argparse
import json
import math
import platform
import statistics
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CHUNKS = ("cli", "ck 500 500\n", 'type "hello', '"\n', 'done "ok"')
FRAME = (1920, 1080)


def summarize(values):
    ordered = sorted(values)
    # Linear interpolation, as in scripts/bench_speed.py.
    index = (len(ordered) - 1) * 0.95
    low = int(index)
    p95 = ordered[low] + (ordered[math.ceil(index)] - ordered[low]) * (index - low)
    return {"median": statistics.median(ordered), "p95": p95}


def measure(sample, warmup, runs):
    for _ in range(warmup):
        sample()
    rows = [sample() for _ in range(runs)]
    return {name: summarize([row[name] for row in rows]) for name in rows[0]}


def replay(commands, pace_ms, clock=time.perf_counter_ns, sleep=time.sleep):
    start = clock()
    parser = commands.LineParser(*FRAME)
    parsed = []
    first = None
    for i, chunk in enumerate(CHUNKS):
        remaining = i * pace_ms * 1_000_000 - (clock() - start)
        if remaining > 0:
            sleep(remaining / 1e9)
        parsed.extend(parser.feed(chunk))
        if parsed and first is None:
            first = clock()
    parsed.extend(parser.flush())
    end = clock()
    if first is None or [cmd.verb for cmd in parsed] != ["click", "type", "done"]:
        raise ValueError("unexpected parser output")
    return {
        "first_command_ms": (first - start) / 1e6,
        "complete_ms": (end - start) / 1e6,
        "lead_ms": (end - first) / 1e6,
    }


def local(commands, instant, batch):
    start = time.perf_counter_ns()
    for _ in range(batch):
        lines = instant.plan(instant.match("new tab", platform="windows"), *FRAME)
    middle = time.perf_counter_ns()
    for _ in range(batch):
        (cmd,) = commands.parse_all("click 500 500", width=FRAME[0], height=FRAME[1], space="norm1000")
    end = time.perf_counter_ns()
    if lines != ["press control+t"] or (cmd.args["x"], cmd.args["y"]) != (960, 540):
        raise ValueError("unexpected shortcut or coordinate mapping")
    return {"instant_us": (middle - start) / batch / 1000, "parse_and_map_us": (end - middle) / batch / 1000}


def git(root, *args):
    try:
        return subprocess.check_output(["git", "-C", str(root), *args], stderr=subprocess.DEVNULL, text=True).strip()
    except (OSError, subprocess.CalledProcessError):
        return None


def compare(current, baseline):
    for key in ("protocol", "environment", "settings"):
        if current[key] != baseline[key]:
            raise ValueError(f"incompatible {key}")
    result = {}
    for metric, stats in current["metrics"].items():
        old = baseline["metrics"][metric]
        result[metric] = {k: 100 * (v - old[k]) / old[k] if old[k] else None for k, v in stats.items()}
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--source", type=Path, default=ROOT)
    parser.add_argument("--baseline", type=Path)
    parser.add_argument("--label", default="working-tree")
    parser.add_argument("--runs", type=int, default=50)
    parser.add_argument("--warmup", type=int, default=5)
    parser.add_argument("--batch", type=int, default=100)
    parser.add_argument("--pace-ms", type=float, default=5)
    args = parser.parse_args()
    if min(args.runs, args.batch) < 1 or args.warmup < 0 or not 0 <= args.pace_ms < math.inf:
        parser.error("runs and batch must be positive, warmup and finite pacing nonnegative")
    root = args.source.resolve()
    sys.path.insert(0, str(root / "src"))
    from powerdive import commands, instant

    for module in (commands, instant):
        if not Path(module.__file__).resolve().is_relative_to(root / "src" / "powerdive"):
            parser.error("expected Powerdive modules under --source/src/powerdive")
    report = {
        "protocol": "powerdive-offline-v1",
        "label": args.label,
        "source": root.name,
        "recorded_at": datetime.now(timezone.utc).isoformat(),
        "head": git(root, "rev-parse", "--verify", "HEAD"),
        "source_tree": git(root, "rev-parse", "--verify", "HEAD:src/powerdive"),
        "upstream_main": git(ROOT, "rev-parse", "--verify", "refs/remotes/upstream/main"),
        "source_status": git(root, "status", "--porcelain", "--", "src/powerdive"),
        "environment": {"os": platform.platform(), "cpu": platform.processor(), "python": sys.version},
        "settings": {"runs": args.runs, "warmup": args.warmup, "batch": args.batch, "pace_ms": args.pace_ms},
        "metrics": measure(lambda: replay(commands, args.pace_ms), args.warmup, args.runs),
    }
    report["metrics"].update(measure(lambda: local(commands, instant, args.batch), args.warmup, args.runs))
    if args.baseline:
        baseline = json.loads(args.baseline.read_text(encoding="utf-8-sig"))
        try:
            report["change_percent"] = compare(report, baseline)
            report["baseline"] = {k: baseline[k] for k in ("label", "head", "source_status")}
        except (KeyError, ValueError, TypeError) as exc:
            parser.error(f"incompatible baseline: {exc}")
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
