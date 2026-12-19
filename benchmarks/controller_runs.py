"""Opt-in Windows controller runs and offline scoring of matched JSON reports."""
import argparse
import hashlib
import json
import math
import platform
import statistics
import subprocess
import threading
import time
from pathlib import Path

SCENARIOS = ("plain", "wrong-focus", "decoy", "delayed")


def schedule(names, runs):
    for scenario in SCENARIOS:
        for pair in range(runs):
            for name in names if pair % 2 == 0 else reversed(names):
                yield scenario, pair, name


def score(row, deadline):
    effects = row["effects"]
    wrong = row["wrong_target"] or any(not e["correct"] for e in effects)
    duplicates = max(0, len(effects) - 1)
    verified = len(effects) == 1 and not wrong
    timeout = row["elapsed_ms"] > deadline or any(e["ms"] > deadline for e in effects)
    success = row["claimed"] and verified and not timeout and not row.get("error")
    return dict(success=int(success), false_success=int(row["claimed"] and not verified),
                duplicates=duplicates, wrong_target=int(wrong), timeout=int(timeout),
                interventions=row["interventions"], model_calls=row["model_calls"],
                latency_ms=effects[0]["ms"] if success else None)


def latency(values):
    if not values:
        return None
    return dict(median=statistics.median(values), p95=sorted(values)[math.ceil(.95 * len(values)) - 1])


def summarize(report):
    names = list(report["variants"])
    expected = list(schedule(names, report["runs"]))
    rows = report["rows"]
    if not names or not expected or [(r["scenario"], r["pair"], r["variant"]) for r in rows] != expected:
        raise ValueError("missing, duplicated or out-of-order matched attempts")
    deadline = report["deadline_ms"]
    result = {}
    for scenario in SCENARIOS:
        result[scenario] = {}
        for name in names:
            scores = [score(r, deadline) for r in rows if r["scenario"] == scenario and r["variant"] == name]
            times = [s["latency_ms"] for s in scores if s["success"]]
            charged = times + [deadline] * (len(scores) - len(times))
            result[scenario][name] = dict(
                attempts=len(scores), verified_ms=latency(times), charged_ms=latency(charged),
                charged_mean_ms=statistics.mean(charged),
                **{k: sum(s[k] for s in scores) for k in scores[0] if k != "latency_ms"})
    return result


def attempt(fixture, driver, scenario, deadline):
    row = dict(claimed=False, effects=[], wrong_target=False, interventions=0, model_calls=0)
    start = time.monotonic()
    ready = threading.Event()
    with subprocess.Popen([fixture, scenario], stdout=subprocess.PIPE, text=True) as proc:
        def elapsed():
            return (time.monotonic() - start) * 1000

        def observe():
            for line in proc.stdout:
                line = line.rstrip("\r\n")
                if line == f"ready pid={proc.pid}":
                    ready.set()
                elif line.startswith("pressed name="):
                    row["effects"].append(dict(ms=elapsed(), correct=line == "pressed name=Powerdive"))
                elif line == "wrong-target":
                    row["wrong_target"] = True

        reader = threading.Thread(target=observe)
        reader.start()
        try:
            if not ready.wait(deadline / 1000):
                raise TimeoutError("fixture startup")
            remaining = (deadline - elapsed()) / 1000
            if remaining <= 0:
                raise TimeoutError("fixture startup")
            run = subprocess.run([driver, "--allow-desktop", str(proc.pid)], capture_output=True,
                                 timeout=remaining, text=True, check=True)
            row.update(json.loads(run.stdout))
        except (subprocess.SubprocessError, OSError, ValueError) as exc:
            row["error"] = str(exc)
        finally:
            row["elapsed_ms"] = elapsed()
            # Drain delayed notifications after controller exit, including duplicates.
            time.sleep(1)
            if proc.poll() is not None:
                row["error"] = "fixture exited early"
            proc.kill()
            proc.wait()
            reader.join()
    return row


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    parser.add_argument("--allow-desktop", action="store_true")
    parser.add_argument("--fixture", type=Path)
    parser.add_argument("--driver", action="append", type=Path)
    parser.add_argument("--layout")
    parser.add_argument("--runs", type=int, default=30)
    parser.add_argument("--deadline-ms", type=int, default=15000)
    args = parser.parse_args()
    if args.allow_desktop:
        if (platform.system() != "Windows" or not args.layout or not args.fixture or
                not args.driver or len(args.driver) > 2 or min(args.runs, args.deadline_ms) < 1):
            parser.error("requires Windows, --layout, --fixture, one or two --driver paths and positive limits")
        drivers = {str(p.resolve(strict=True)): p.resolve() for p in args.driver}
        if len(drivers) != len(args.driver):
            parser.error("duplicate driver")
        def digest(path):
            return hashlib.sha256(path.read_bytes()).hexdigest()
        report = dict(variants={k: digest(v) for k, v in drivers.items()}, runs=args.runs,
                      deadline_ms=args.deadline_ms, fixture_sha256=digest(args.fixture),
                      layout=args.layout, os=platform.platform(), cpu=platform.processor(),
                      provider="scripted", model=None, start="cold", input="typed", app="Win32 fixture", rows=[])
        with args.report.open("x", encoding="utf8") as out:
            for scenario, pair, name in schedule(list(drivers), args.runs):
                row = attempt(args.fixture.resolve(), drivers[name], scenario, args.deadline_ms)
                report["rows"].append(dict(scenario=scenario, pair=pair, variant=name, **row))
            json.dump(report, out, indent=2)
    else:
        report = json.loads(args.report.read_text(encoding="utf8"))
    summary = summarize(report)
    print(json.dumps(summary, indent=2))
    return int(any(s["success"] != s["attempts"] for group in summary.values() for s in group.values()))


if __name__ == "__main__":
    raise SystemExit(main())
