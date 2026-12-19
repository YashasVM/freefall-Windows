# Powerdive agent engineering review

18 December 2026 · Working tree based on `58300a0`, including local changes · Windows desktop client and its Python planner

> This audit records the pre-implementation baseline. See [Windows agent implementation and validation](WINDOWS_AGENT_IMPLEMENTATION.md) for the updated behavior and remaining gaps.

## Decision

Optimize **time from request to independently verified outcome**. A fast wrong click can cost an entire recovery turn. A duplicate import can require manual cleanup. Count both as failures even if the planner reports success.

The highest return is to let Windows execute and verify common operations locally, calling the model for intent, unfamiliar layouts and recovery. Keep the Rust client, Python planner, streaming command parser, input cleanup and cancellation. There is no measurement here that justifies a language rewrite. Start with one Settings page and one real Explorer-to-Premiere drag. These exercise different failure modes and provide useful release tests.

Today the broadest mode sees the primary display but loses the structured controls available in single-app mode. It can issue mouse drags, yet cannot tell from that command whether the right file landed. Its default completion check can accept an unsupported success claim. These are the main obstacles to leaving it alone with a task.

## Evidence and limits

I traced the interactive Windows path through the desktop controller, native client, private pipe, Python session, planner, provider and executor. This review concerns the checkout as found. The existing root audit describes earlier behavior in places. For example, fullscreen mouse-only input now permits a foreground transition (`clients/windows/src/win/input.rs:288–315,454`), and the live transcript handler checks likely echo before handling cancellation (`clients/windows-desktop/src/voice/live.rs:336–360`). Keep regression tests for both.

The focused Python suite passed 177 tests. The native library run passed 87 tests with one ignored. These checks cover components and planner behavior. They do not establish real desktop task success. The offline Python benchmark on this Windows 11 machine used 30 samples, five warmups, batches of ten and synthetic chunks paced at 5 ms.

| Local operation | Median | p95 |
|---|---:|---:|
| Match and plan “new tab” | 4.53 µs | 4.64 µs |
| Parse and map a click | 9.27 µs | 10.05 µs |
| First parsed command from paced replay | 5.52 ms | 5.78 ms |
| Complete paced replay | 20.36 ms | 20.63 ms |

The last two rows include artificial sleeps. No row measures inference, actual input or a Windows task. The native fixture independently checks a field and button but excludes the planner, safety gate and desktop shell. The browser fixture lacks an integrated agent driver. See `benchmarks/windows_baseline.py:35–69`, `benchmarks/native/README.md` and `benchmarks/README.md:1–7`. I did not operate Premiere, change Settings, send live screen data to a provider or benchmark competitors. The priorities below are based on code paths and failure consequences. No end-to-end speedup has been established.

## Findings in implementation order

### P0 · Make success mean the requested effect occurred

1. **The default verifier can abstain and still produce success.** The Windows bridge sets `decider="local"` (`clients/windows-desktop/src/bridge.py:637`). The local decider returns no probability for both completion and replanning (`src/powerdive/decide/local.py:237`). The planner checks launch mismatches and some unchanged screens, but exempts the local decider from its missing-verdict failure (`src/powerdive/brain/loop.py:1532–1554,1681–1728`). The test named `test_local_visual_completion_is_unverified` actually asserts `done` with no probability (`tests/test_brain.py:504–510`). A different window animating is poor evidence of an import. Separate conversational answers from actions. Require a matching state read, a task-specific visual check or an explicit unverified result for mutations. Test a wrong tab, an unchanged setting and a moving preview behind a failed drop.

2. **Routine replay skips final verification.** In `src/powerdive/server/routines.py:44–85`, intermediate steps wait for a newer frame, even if unrelated. The last dispatch can lead straight to “Routine finished”. Store a precondition and expected result per step. Reuse the existing distinction between an unposted refusal and an uncertain effect. After a timeout, inspect the destination before trying again. Test an acknowledged click that does nothing and an import whose acknowledgment is lost.

3. **Automatic approval is too broad for a long task.** The listening UI explicitly offers approval including sending and deleting. The automatic primary Drive branch confirms requests while listening (`clients/windows-desktop/ui/index.html:94–97`, `clients/windows-desktop/src/controller.rs:752–777`). This applies to requests reaching that branch, not every hard block. Replace the checkbox with a task grant covering allowed apps, selected files, project, permitted effects and expiry. Routine steps inside that scope run unattended. Stop on an unexpected destination, irreversible action outside scope, elevation prompt or user takeover. Screen text cannot expand the grant. Keep Stop and held-input cleanup independent of model response.

### P0 · Give desktop Drive reliable Windows actions

4. **The cross-app planner loses UI Automation (UIA).** The native session advertises and sends element tables only for a bound app. Element commands require that binding (`clients/core/src/session.rs:230–235,457–465,942–967`). Python accepts desktop tables, but this client does not supply them. The voice path already inspects foreground controls separately (`clients/windows/src/visible.rs:122–248,320–398`). Build a shared foreground resolver. Give each observation a short-lived identity containing window handle, PID, process start time, display, layout generation and frame sequence. Invalidate on focus or layout change. Expose just the relevant controls and recheck owner, enabled state and sensitive fields before acting. Preserve single-app isolation.

5. **Launching and navigation depend on how the same request arrived.** Voice has a local app resolver and navigation shortcuts (`clients/windows-desktop/src/voice/live.rs:209–300`, `clients/windows/src/navigation.rs:5–48`). The core planner's open action requires a binding (`clients/core/src/session.rs:919–940`). The Windows desktop prompt directs it through Start, typing and visible result selection (`src/powerdive/brain/prompt.py:311–325`). Both typed and spoken fullscreen Drive get that voice prompt because the flag tests scope and mode (`src/powerdive/server/session.py:883–886`). Share a typed action registry across entry points. Resolve installed app IDs, known Settings pages and window identities locally. Keep arbitrary command lines out of the launcher. Pass input modality separately. Test identical typed and spoken tasks against the same routing cases.

6. **A drag is four events.** The shipped Rust plan emits source move, down, destination move, up (`clients/core/src/plan.rs:189–194`). The click glide matches a different event shape (`clients/windows/src/win/input.rs:326–340,465–496`). Python's interpolated drag in `src/powerdive/act/events.py:97–104` does not improve this client. There is no dedicated source selection, drag activation, hover feedback or drop verification in that plan. A simple canvas can work while an Explorer drop fails. Implement the gesture described below in Rust, with one cancellable owner of the mouse. Do not hold the button across a network round trip.

7. **Primary display is hard-coded.** Typed and listening paths choose display 1, and consent checks match it (`clients/windows-desktop/src/controller.rs:197–223,365–395`). Virtual-screen input mapping alone cannot show the agent a panel on another monitor. Add a display picker, per-display consent, a low-resolution overview of selected displays and full-resolution crops on demand. Convert all observations through one versioned physical-pixel map. Test left-of-primary origins, 100%/150% scaling and removal mid-drag. Never silently broaden a private capture.

### P1 · Remove waits between useful actions

8. **A desktop click consumes a planner turn.** Following lines are ignored after click or double-click (`src/powerdive/brain/loop.py:1205–1215,1240–1249`). Drive defaults to ten turns (`src/powerdive/config.py:129–134,280–285`). Several clicks can exhaust most of that budget. Preserve the focus check. Allow a short local sequence such as focus field → confirm field identity → enter value → read back. Invalidate remaining steps on a mismatch. For longer workflows give each phase a checkpoint, elapsed-time limit and retry budget. Extend only on verified progress.

9. **Capture and settling run on different timers.** Desktop Drive schedules reaction capture after 85 ms, then at 180 ms intervals within 650 ms. Busy fallback is one second. The reaction path excludes private Drive (`clients/windows/src/desktop.rs:500–502,588–615`). Python can then wait for 250 ms of quiet within a default 1.5 s response budget (`src/powerdive/brain/loop.py:1407–1431`, `src/powerdive/config.py:160`). These are scheduling rules, not additive measured delays. An animated timeline may keep resetting quiet time. Wake on target state changes or a fresh relevant crop. Stop waiting when the expected effect matches. Retain a bounded fallback for slow apps and the existing capture-versus-post timestamp checks.

10. **Pointer animation consumes real time.** A 900-pixel click has a nominal 150 ms glide at default pace or 97.5 ms at fast pace, before scheduling and checks (`clients/windows/src/win/input.rs:342–368`). Offer immediate verified positioning for ordinary clicks. Keep the final hit test, human movement detection and cancellation. Give drag gestures a separate timing policy. Measure missed targets and takeover latency alongside time saved.

11. **Warm provider still creates a thread per stream.** The controller can consume a prepared worker or start a brain. The bridge warms ChatGPT, but each stream requests thread start and then turn start (`clients/windows-desktop/src/controller.rs:597–620`, `clients/windows-desktop/src/bridge.py:641–650`, `src/powerdive/providers/chatgpt.py:835–865`). Instrument process startup, thread setup, first executable command and final response separately. Compare fresh threads with one task-scoped thread if supported, checking stale context, token growth and cancellation. Never reuse task data across users or unrelated grants. First reduce the number of calls.

12. **Full-screen capture copies the full image before conversion.** The full-monitor branch requires the region to equal display bounds, then crops it into another allocation before JPEG encoding (`clients/windows/src/win/capture.rs:568–584`, `clients/windows/src/frame.rs:56–70,161–174`). At 3840×2160 that BGRA copy alone is about 31.6 MiB per frame. Pass the original buffer through when origin and dimensions exactly match. Reuse conversion buffers and benchmark encoded size, CPU and tail latency at 1080p and 4K. Preserve private masking and layout validation. Use an overview plus detailed target crops for small controls.

13. **Unchanged element tables still cost a tree read.** The client walks the tree before comparing tables and again when resolving an action (`clients/core/src/session.rs:463–490,962–986`). The Windows tree walk has a 380 ms budget (`clients/windows/src/win/ax.rs:311–331`), not a measured duration. Cache stable subtrees, invalidate on relevant changes and revalidate the individual target at dispatch. Fall back to a full scan on ambiguity. Measure slow or hung providers before moving UIA work off the input loop.

## Two release scenarios

### Explorer → Premiere Pro

Use a scratch project, an explicitly selected local fixture clip and a known empty bin. Treat importing media and placing it on a sequence as distinct results.

1. Resolve the exact source path, Explorer selection, project, panel and optional sequence, track and time. Check for an existing matching item before acting. Do not infer identity from a duplicate filename.
2. For a literal drag, make source and destination visible on authorized displays. Record both window identities and bounds. Verify the source under the pointer, press, move beyond the system drag threshold, follow a short sampled path and hover over the intended panel. Recheck the destination and available drop feedback before release.
3. On takeover, unexpected modal, invalid target or layout change, cancel the gesture and release owned input. Reconcile the resulting project state even after cancellation. Test interruption before down, mid-path, during hover and immediately after release.
4. Verify one matching media item in the requested bin. For timeline placement also verify sequence, track and start time. If a panel exposes insufficient state, use a fresh targeted image or a version-tested Premiere integration. Report uncertainty when the available evidence cannot distinguish the file or position.
5. If the user requested only an import, benchmark a supported app integration or Import dialog against pointer control. If they requested a drag, record whether the actual gesture succeeded. Never score a fallback import as a passing drag.

### Windows Settings

Start with “open Display settings and report the current scale”. Map the intent to a reviewed page identifier, open it locally, verify the Settings window and page heading, resolve the selected display and read the scale. Compare the result with an independent fixture reading. Repeat from Settings closed, already on the page and on another page. Test typed and spoken input.

Next, on a disposable profile, change a reversible preference such as showing file extensions in Explorer. Record the previous state, skip if already correct, apply once, reopen and read back, then restore and verify the baseline. Exercise missing controls, localization and policy-disabled options. A blocked control is a reported constraint. Never attempt to bypass Windows access boundaries.

## Measurement and delivery

Add one trace ID per task and one per action. Log monotonic durations in each process and correlate by ID. Record route, cold/warm state, speech endpoint, transcription final, worker ready, capture, encoding, UIA, provider startup, first command, gate, input posted, effect observed, completion and stop-to-release. Keep raw screenshots, file paths and dictated content out of performance logs by default.

1. **First change** — integrate a scripted native fixture with the actual desktop controller and an independent result checker. Add a decoy animation, wrong-focus case and delayed acknowledgment. Fail the run on false completion or duplicated effects. Run the same fixture through a live planner separately.
2. **Second change** — implement foreground binding and the Settings read workflow. Compare screenshot-only and local routes with identical starting states. Require zero planner calls after a deterministic intent match.
3. **Third change** — build a two-window drop fixture that records the payload and destination. Pass cancellation and ambiguous-result tests before testing in a scratch Premiere project.
4. **Then optimize** — compare event-driven waits, instant clicks, capture reuse and provider reuse one at a time. Expand to multi-display and longer checkpointed jobs after ownership and recovery tests pass.

For each scenario record at least 30 matched runs per variant for screening, alternating order. Separate cold and warm starts, typed and voice, fixture and real app. Use 100 or more runs for release tail estimates. Publish success counts, false successes, duplicate effects, interventions, model calls, median and p95 time to verified effect, and timeout counts. Keep failures in the denominator. Show successful-run latency separately and charge failures the deadline in a second aggregate. Record build, hardware, display layout, app version, provider and model.

Proposed initial gates, pending a baseline: no observed wrong-target effects, duplicate imports or false successes. At least 99/100 verified warm Settings reads and 95/100 verified literal drops on a fixed supported layout. Target p95 under 100 ms from recognized local intent to first input and under 100 ms from Stop to release of owned input. Report cold app launch, media processing and speech latency separately and include them in user-visible totals. These are engineering targets, not measured guarantees.

## Reproduce the offline checks

Run from the repository root in PowerShell.

```powershell
.venv/Scripts/python.exe -B benchmarks/windows_baseline.py --label audit --runs 30 --warmup 5 --batch 10
cargo test --manifest-path clients/Cargo.toml --locked --offline -p powerdive-windows --lib --quiet
.venv/Scripts/python.exe -m pytest -q tests/test_brain.py tests/test_local_decider.py tests/test_settle_race.py tests/test_drive_draw_and_turns.py tests/test_elements.py tests/test_planner_repeats.py tests/test_background_recovery.py
```
