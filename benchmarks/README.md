# Windows benchmarks

The scripted Windows controller benchmark uses a native fixture. The separate
browser tasks in `tasks.json` and `fixture.html` still require an external agent.
The comparison tool does not operate Skydive or collect its data.

## Scripted Windows controller

Build and test offline from the repository root.

```powershell
cargo build --locked --offline --release --manifest-path benchmarks/controller/Cargo.toml
python -B -m unittest discover -s benchmarks -p test_controller_runs.py
```

Only run the next command on a disposable interactive Windows desktop. Use the
actual layout description. Supply a second `--driver` pointing at another build
of the same harness for matched AB/BA runs. Keep the fixture fixed.

```powershell
$bin = "benchmarks/controller/target/release"
python benchmarks/controller_runs.py trials.json --allow-desktop --fixture "$bin/bench-fixture.exe" --driver "$bin/controller-bench.exe" --layout "single 1920x1080 100%" --runs 30
python benchmarks/controller_runs.py trials.json
```

Each trial launches fresh processes. Timing begins before fixture launch and
ends at receipt of the exact Name value on stdout. The controller must also
finish within the deadline. The observer drains another second for duplicates.
A wrong value, changed password at press, extra press, missing acknowledgment,
timeout or controller failure fails the attempt and the command. A false success
means Completed without exactly one correct effect. Late correct effects count
as timeouts. Confirmation requests count as interventions and stop the trial.
The report retains all attempts, binary hashes, successful latency, nearest-rank
p95 and deadline-charged latency. Use 100+ pairs for tail estimates.

The harness compiles the desktop controller and settings directly. A scripted
in-memory peer replaces Brain and uses an Ollama settings identifier only to
pass controller validation. No provider runs. Speech and history are disabled.
The real private Background session resolves UIA elements and dispatches input.
The fixture build instruments the existing Win32 source for a changing label,
initial button focus and a 400 ms acknowledgment delay on the UI thread.
This measures cold typed fixture runs only. It excludes Tauri UI, voice, live
planning, warm sessions and effects outside the fixture.

## Offline baseline

Run from the repository root in PowerShell. The harness uses Python and the
selected Powerdive source tree. No installed package, API key, display, or
model is required. Git provides optional metadata. Use a separate clean
upstream checkout at the revision you intend to compare. If needed, create
one from the existing local upstream ref with
`git worktree add --detach ../powerdive-upstream upstream/main`.

```powershell
$python = uv python find --offline
& $python -B -m unittest discover -s benchmarks -p test_windows_baseline.py
& $python -B benchmarks/windows_baseline.py --source ../powerdive-upstream --label upstream | Set-Content -Encoding utf8 upstream.json
& $python -B benchmarks/windows_baseline.py --label windows --baseline upstream.json | Set-Content -Encoding utf8 windows.json
```

You can set `$python` to your Python executable instead. Use the same machine,
interpreter, power mode and idle conditions for both runs. Repeat in reverse
order to check noise. Check each source's HEAD and source_status (empty means
clean under src/powerdive). upstream_main records the harness repository's
local remote ref without fetching. Missing Git information is null.

By default each scenario discards 5 warmups and summarizes 50 samples with
median and linearly interpolated p95, following scripts/bench_speed.py.
Override with `--warmup`, `--runs`, `--batch` and `--pace-ms` on both runs.

* Five text chunks arrive at target offsets 0, 5, 10, 15 and 20 ms.
  first_command_ms ends when LineParser emits the click. complete_ms ends
  after flushing the final unterminated done line. lead_ms is the paired
  difference per replay. Pacing and OS scheduling dominate these clocks.
  Use zero pacing to isolate parser overhead more closely.
* instant_us measures matching and planning the Windows phrase "new tab".
  parse_and_map_us parses and maps a normalized center click to a 1920x1080
  frame. Each sample averages 100 calls per component, so p95 describes
  batch averages. No commands execute.

change_percent is 100 times (current minus baseline) divided by baseline,
or null for a zero denominator. Negative latency changes mean faster.
A larger lead means earlier availability relative to completion. Comparison
requires matching protocol, environment and settings.

These are shared Python components. Identical code across checkouts should
show timing noise. This cannot establish a native Windows client speedup,
model inference time, screen capture speed or end-to-end responsiveness.
Skydive has no equivalent internal measurements here. Leave its results
unmeasured until a separate common external task can time both products
from the same trigger to the same visible result and record success rates.

## Desktop task comparison

Open `fixture.html` locally in the same browser/version on each tested machine.
The fixture records verified outcome and timings, and provides an explicit
`window.benchmark.prepare(task_id)`, `start()` and `result()` API for an external
controller. A manual Start trial click includes any delay in delivering the prompt;
label manual measurements accordingly. Add system, repeat, platform and condition
metadata before giving a row to the comparator. No data is sent anywhere.

`test_fixture.cjs` verifies all six tasks and two negative outcomes using Playwright
and installed Edge in headless mode. With Playwright installed in a dev tools folder:

```powershell
$env:NODE_PATH = (Resolve-Path .tools/browser-tests/node_modules).Path
node benchmarks/test_fixture.cjs
```

These scripted checks validate the fixture and must never be reported as AI scores.

`tasks.json` defines fixed-button, exact-text, scrolling, multistep-form,
moving-target and interrupted-input recovery tasks. These are our custom tasks,
not OSWorld. They require a disposable fixture and independent outcome verification.
Use 20 recorded attempts per task; preserve failures and rotate execution order.
The interrupted-input task measures application-state recovery, not emergency-stop
latency. Add a separate native stop-latency measurement during engine validation.

Record one JSON object per line in UTF-8 files:

```json
{"system":"windows-port","task_id":"fixed_button","repeat":1,"success":true,"total_ms":850,"first_action_ms":420,"condition_id":"fixture-v1-matched-config","platform":"Windows 11","timeout":false}
```

This row is an example, not a measured result. Use distinct `system` names for
Skydive, upstream Powerdive and the port. Include an `environment` object with model,
tier, hardware, app/build, display and network details. Only reuse a `condition_id`
when those conditions match; model comparisons must use distinct conditions.
Skydive's fixed model and macOS runtime may prevent a matched comparison. In that
case report separate product results without attributing the difference to our port.

```powershell
& $python -B -m unittest discover -s benchmarks -p 'test_*.py'
& $python -B benchmarks/compare_runs.py skydive.jsonl upstream.jsonl windows.jsonl
```

The tool rejects duplicate or invalid trials and reports missing standard trials,
success denominators, failures and timeouts. Task latencies use successful trials
and nearest-rank p95; the offline suite uses interpolated p95. Paired timing
differences require identical task/repeat sets and condition IDs, and include only
pairs where both succeeded. Read success rates alongside those differences.
Cross-platform differences are labeled. Environment metadata is recorded by the
experimenter, not independently verified by the comparator.

## Existing Powerdive benchmarks and published references

`scripts/bench_speed.py` already exercises the real Python pipeline with simulated
STT/planner/decider timings. `powerdive bench live` uses a macOS FixtureApp and real
providers. Preserve both; port the latter's independent outcome checks after the
Windows fixture and audio paths work. Neither has been run as part of this baseline.

See [published references](published-references.md) for sourced Skydive and upstream
claims, their measurement boundaries and what remains unmeasured. Saved JSON under
`results/` is our local evidence; published claims are never inserted as trial rows.
