# Windows implementation checkpoint

Started: 2026-12-16 01:59:52 UTC. Deadline: 2026-12-16 13:59:52 UTC (19:29 IST).
Public repository: https://github.com/YashasVM/freefall-Windows

## Active work and ownership

- Active integration owner: Round 2 Gemini 4 Neon continuation thread ([Resume Windows port Round 2 integration (Neon continuation)](t3-thread://v2/e10cde79-7c26-4cdd-94e7-dc4bcecb9fc8/mcp:launch:3220123d57fefdfef4e0d720c6961f77d487dc5c2744eb9a8a49152a1d1df66a)), taking over after verified Round 2 usage limit exhaustion on the primary `codex` thread at 2026-12-16 07:19 UTC. Parent owns integration, packaging, CI, benchmarks, and commits/pushes.
- Primary `codex` thread (`gpt-6-astra`): [Plan macOS Computer Use Windows Port](t3-thread://v2/e10cde79-7c26-4cdd-94e7-dc4bcecb9fc8/b554c82e-5cc0-4eb9-be2c-44a561516f9e) — failed on verified Codex usage limit exhaustion (`02:09 UTC` and `07:19 UTC`); its 15-minute idle recovery schedule (`scheduled-task:9f1674c1-1381-4dcd-98d6-1e1f9b48cd4a`) is paused.
- Round 1 workers (completed and integrated in `0558c31` / `6a2a22e` / `0d37224`): `codex-3` (engine), `codex-4` (desktop), `codex-additional` (Python brain/ACLs/Codex trust).
- Round 2 workers:
  - `codex-additional` / Astra 6.3 ([Complete Windows voice and spoken replies](t3-thread://v2/e10cde79-7c26-4cdd-94e7-dc4bcecb9fc8/thread:delegated-task:command%3Amcp%3A8e0b546d-713f-4671-8306-ab8fc35d3278%3Adelegate-task%3A931ff597-e109-44c4-ae5b-45b3c4b83dbe)): **completed** at 07:22 UTC (local streaming dictation, Windows SAPI spoken replies, push-to-talk, `docs/WINDOWS_VOICE_CONTRACT.md`).
  - `codex-4` / Astra 6.3 ([Complete desktop history routines and settings](t3-thread://v2/e10cde79-7c26-4cdd-94e7-dc4bcecb9fc8/thread:delegated-task:command%3Amcp%3A8e0b546d-713f-4671-8306-ab8fc35d3278%3Adelegate-task%3A0eda6f76-169d-4c95-92f0-59cb285ddee0)): **completed** at 07:39 UTC (history, routines, app notes, memory controls, model discovery, trusted ChatGPT-plan Codex support, onboarding, Drive consent UI, overlay controls, local launcher UI, routine lowercase-role matching, `docs/WINDOWS_DESKTOP_CONTRACT.md`).
  - `codex-3` / Astra 6.3 ([Complete native overlays and consented drive](t3-thread://v2/e10cde79-7c26-4cdd-94e7-dc4bcecb9fc8/thread:delegated-task:command%3Amcp%3A8e0b546d-713f-4671-8306-ab8fc35d3278%3Adelegate-task%3Ad23bbf4d-9270-4ead-830a-a1cc334044cd)): Round 2 overlay/companion/drawing/launcher milestone integrated in `0cf1721`; follow-up overlay scan/z-order/protocol doc reliability pass completed before hitting usage limit at 07:45 UTC and integrated in `3ea90d9`.

Shared checkout. Integration owner commits/pushes coherent changes; workers do not commit.

## Verified progress

- **Round 2 engine overlays, drawing protocol, companion & local launcher**: native GDI+ click-through `WDA_EXCLUDEFROMCAPTURE` guide overlays, persistent/fading marks, protected password-field masking, companion motion, `draw.event` handling, fixed-choice manual launcher (`desktop::open_local`), target-only wire `open`, and 4 new hosted opt-in native E2E tests in `clients/windows/tests/e2e_windows.rs` (11 total). Verified locally on Rust 1.98.1: `cargo fmt --all --check`, `cargo clippy --all-targets --locked -- -D warnings`, and all 128 headless tests (including real Python brain + scripted Guide loopback).
- **Round 2 local voice & spoken replies**: `src/freefall/audio/windows_worker.py`, `clients/windows-desktop/src/speech.rs`, updated `voice.rs` / `ui/voice.ts`, and `docs/WINDOWS_VOICE_CONTRACT.md`. Local streaming PCM dictation with provisional/final transcripts (never auto-submitting), opt-in Windows SAPI replies with immediate interruption/purge, Space hold and optional global `Ctrl+Shift+Space`, and saved device/model/language preferences.
- **Round 2 desktop library, routines, settings & integration**: `clients/windows-desktop/` (`src/library.rs`, `ui/library.ts`, `tests/test_bridge.py`, updated `controller.rs`, `brain.rs`, `bridge.py`, `main.rs`, `settings.rs`, `credentials.rs`, `ui/`) plus `src/freefall/elements.py`, `src/freefall/tasks/routines.py`, and `docs/WINDOWS_DESKTOP_CONTRACT.md`. Opt-in history, routines with replay, app notes, memory controls, Ollama/LM Studio/vLLM/OpenRouter/Vercel model discovery, trusted ChatGPT-plan Codex checks, onboarding, explicit Drive consent, overlay controls, and local launcher UI. Verified locally on Rust 1.98.1: `npm run build`, 22 Vitest UI tests, `cargo fmt --check`, `cargo clippy --all-targets --locked -- -D warnings`, 29 Rust tests (`--include-ignored --test-threads=1`, including private-pipe DB persistence and routine replay), and 105 targeted Python tests (incl. `test_bridge.py`, `test_windows_voice_worker.py`, `test_routine_steps.py`, `test_routines.py`).
- **Hosted Round 2 full validation (`6d7a899`, `Windows port` `49747726446`, `CI` `49747726548`, `Scorecard` `49747726486`)**: 100% green across every workflow and job:
  - `native` (all **11/11** real `windows-latest` desktop E2E tests passed, including `private_pixels_stay_with_the_selected_instance_under_occlusion_and_exit` after fixing WGC drop order in `3ea90d9`, plus all 4 new guide/overlay/launcher tests and all drive/background tests).
  - `desktop` (`npm ci`/`build`/22 Vitest UI tests, `tests/test_bridge.py`, Rust `1.98.1` `cargo fmt`, `clippy --all-targets --locked -- -D warnings`, 29 Rust tests `--include-ignored --test-threads=1`, and `cargo build --release --locked`).
  - `CI` (all 15 active jobs: `python-windows/ubuntu/macos`, `rust-windows/ubuntu/macos`, `linux-e2e`, `swift`, `lint`, `schema`, `install`, `audit`, `gitleaks`, `leak-scan`, `workflows`).
- **Hosted native component benchmark comparison (`49747726446`, `benchmarks/results/windows-native-forward-6d7a899.json` & `windows-native-reverse-6d7a899.json`)**: 20/20 successes on all four forward/reverse runs comparing upstream `736c8378` vs port `6d7a899` on the identical shared fixture (no model/agent scores implied). Fixing the WGC 100 ms still-window spin in `3ea90d9` reduced `capture_jpeg_ms` median from `125.06 ms` to **`2.51–2.55 ms`** (upstream `2.11–2.16 ms`), `uia_query_ms` is **`18.31–18.36 ms`** (**-14.5% faster** than upstream `21.44–21.46 ms`), `uia_insert_ms` is `19.17–19.47 ms` (upstream `8.32–8.56 ms`, reflecting live ownership/password/geometry revalidation), `uia_invoke_ms` is `14.92–15.01 ms` (upstream `9.33–9.49 ms`), `fixture_feedback_ms` is `1.50–1.65 ms` (upstream `1.50–1.51 ms`), and `total_ms` dropped from `153.05 ms` to **`56.87–56.96 ms`** (upstream `42.88–42.89 ms`).
- **Hosted full MSI lifecycle validation (`49746227780`, unsigned preview)**: **100% green** on isolated `windows-latest` — built full desktop + local speech (`onnxruntime`/`onnx_asr`/`sounddevice`/`pywin32`) MSI, passed `verify-msi.ps1 -ExpectDesktop -ExpectLocalSpeech` (after fixing `MAX_PATH` extraction path length in `c0b8188`), and passed full `test-install.ps1` lifecycle: `msiexec /i` install (`53.6 s`, exit `0`), real installed WebView2 desktop app launch + UIA automated checks (`initial-render`, `review-before-start`, `offline-demo` 5 preview results / 0 failed, `settings` — all 4 passed and screenshots visually inspected), launcher deletion + `msiexec /fa` repair (`118.3 s`, exit `0`), `0.2.0 -> 0.2.1` upgrade (`153.1 s`, exit `0`), `0.2.1 -> 0.2.0` downgrade refusal (`0.6 s`, exit `1603`), and clean `msiexec /x` uninstall (`82.4 s`, exit `0`).
- **Round 2 offline baseline (`benchmarks/results/windows-port-round2.json` vs `windows-initial.json`)**: `first_command_ms` median `5.478 ms` (-2.6%), `complete_ms` median `20.341 ms` (-0.8%), `lead_ms` `14.897 ms`, `instant_us` `4.401 us`, `parse_and_map_us` `8.804 us`.
- **Windows engine (`0558c31`)**: `clients/windows/src/desktop.rs` + `docs/WINDOWS_ENGINE_CONTRACT.md` (`start_with_transport`, prompts, cancellation, app selection, typed events), expiring request-specific confirmations with replay protection, hardened input/foreground/held-input/capture/display/UIA security, and 5 opt-in native E2E tests (including same-name process occlusion + decoded JPEG pixels + process exit). Rust 1.98.1 `cargo fmt --check`, `cargo clippy -- -D warnings`, and all headless tests passed.
- **Python brain, ACLs, Codex trust & speech portability**: Windows `%LOCALAPPDATA%\Freefall\brain` data root (preserving existing `~/.freefall`), `pywin32` protected-DACL ACL checks, native `codex.exe` trust checks (refusing scripts/reparse points/API-key-only implicit billing), local speech readiness, and `docs/WINDOWS_PYTHON_CONTRACT.md`. Windows pytest broad suite: 2,483 passed (21 skipped, 1 interactive deselected); `python-windows`, `python-ubuntu`, and `python-macos` CI jobs all succeeded on `0d37224`.
- **Windows Tauri 2 desktop shell (`0d37224`)**: `clients/windows-desktop/` + `docs/WINDOWS_DESKTOP_CONTRACT.md` with tray/single-instance handling, app-specific disclosure & consent, Credential Manager storage, private inherited-pipe Python child supervision (`bridge.py`), one-shot confirmations, and local voice dictation (`voice.rs` / `ui/voice.ts`). Verified: `npm run build`, 4 Vitest UI tests, `ruff check/format` on `bridge.py`, Rust 1.98.1 `cargo fmt`, `cargo clippy -- -D warnings`, 11 unit tests, and 3 real-brain private-pipe E2E tests (`private_brain_roundtrip`, `managed_demo_stop_restart_and_clear`, `local_catalog_over_private_pipe`).
- **Isolated real-desktop Windows E2E CI**: `Windows port` run `49701780791` and cross-platform `CI` run `49701780907` on `0d37224` passed all 5 real native Windows desktop E2E tests on `windows-latest` (`full_screen_capture_sends_the_primary_display`, `drive_holds_are_tracked_released_and_kept_on_the_target`, `the_hooks_see_the_users_escape_twice_and_ignore_the_agents`, `private_background_session_types_and_presses_through_ui_automation`, `private_pixels_stay_with_the_selected_instance_under_occlusion_and_exit`), plus `rust-ubuntu`, `rust-macos`, `linux-e2e`, `swift`, `install`, `lint`, `schema`, `audit`, `leak-scan`, and `gitleaks`.
- **Full-payload WiX 5 Desktop MSI built and verified**: `Freefall-Windows-0.2.0-x64.msi` (SHA-256 `8CB871AA339DEC385D1B028D0AB435CDBAE7601FBB419EB79484A4E8A18314F1`, unsigned preview) bundling `bin\freefall-windows.exe`, `freefall-desktop.exe`, standalone CPython 3.12.16 + `freefall[voice]` + `pywin32==312`, WebView2 launch condition, Start Menu shortcut, and fork-distinct `UpgradeCode`. Verified zero build-machine path leaks and passed `verify-msi.ps1 -ExpectDesktop` (COM metadata/LaunchCondition/Shortcut checks, `msiexec /a` extraction, isolated `-I -B` and `-B` `pywin32`/brain imports, and a real offline fake-brain dry-run between the extracted bundled brain and extracted CLI).
- **Benchmarks**: Offline baseline (`benchmarks/results/windows-port-integrated.json` vs `benchmarks/results/windows-initial.json`) shows parity within noise (`first_command_ms` median `5.595 ms` [-0.57%], `complete_ms` median `20.559 ms` [+0.23%], `instant_us` median `4.130 us` [+0.17%], `parse_and_map_us` median `8.440 us` [-2.77%]). Local 6-task desktop benchmark fixture (`benchmarks/fixture.html`, `benchmarks/test_fixture.cjs`) passes headless Edge/Playwright checks (fixture validation only; no agent scores recorded).
- **CI & workflow security**: Fixed `zizmor` findings (`persist-credentials: false` in `windows-port.yml`, `actions/setup-node@v7.2.0` with `package-manager-cache: false` in `windows-port.yml` and `release.yml`), added Windows desktop CI job to `windows-port.yml`, and verified `zizmor` (`No findings to report`) and `scripts/ci/gate.py` (`pins`, `leaks`, `conflicts`, `workflows`: all OK).

## Remaining interactive / release validation

1. Interactive hardware & accessibility validation on an isolated desktop: live microphone recording/unplug/replug/model download, physical SAPI audio output & barge-in latency, global `Ctrl+Shift+Space` shortcut conflicts, mixed multi-monitor DPI scaling, and screen-reader (NVDA/Narrator) keyboard traversal.
2. Live provider sign-in checks (ChatGPT-plan Codex, hosted vision APIs, local Ollama/LM Studio/vLLM) and matched live desktop agent trials on `benchmarks/fixture.html` (plus real macOS/Skydive comparisons when access is available).
3. Code signing and timestamping before publishing any signed release (preview MSI remains unsigned).

## Continuity

T3 idle recovery schedule: `scheduled-task:9f1674c1-1381-4dcd-98d6-1e1f9b48cd4a`,
every 15 minutes, bound to this thread. Disable it at completion or deadline.
It is not a watcher for running delegates and must not poll them.

Available tools do not expose Codex account five-hour quota/reset. A T3 feedback
report was filed. Do not fabricate quota or select a supposedly fullest account.
User authorized a new-thread transfer if verified remaining quota falls below 10%
and reset is over 2–3 hours away (use over 3 hours). Preserve this checkpoint and
avoid duplicate workers if a supported handoff becomes possible.

Latest user instruction adds a Gemini 4 Neon coordinator checking every 30 minutes.
Neon thread: `mcp:launch:d5547cbf3eae398d1dd767fc9b695594c13932247dc3db537e5d78a8babaea84`.
Schedule: `scheduled-task:command:mcp:b458b118-fc45-4697-87c2-56736bad65a3:schedule-task:neon-continuity-schedule-v1`.
On verified account exhaustion it may create a linked Neon continuation, preserving
ownership and avoiding duplicate workers. Unknown quota is not exhaustion. Its
deduplication ledger is `.scratch/neon-continuity-ledger.json`. Disable at deadline.

The recovery task cannot bypass approvals, explicit user pauses or service limits.
Agent UI only on workspaces 5/6; preserve focus and workspaces 1–4. Run native
focus/input tests on an isolated desktop/VM or hosted Windows runner.

## Next integration steps

1. Add repeatable PowerShell development/build/test commands.
2. Integrate engine and desktop contracts; exercise fake brain end to end.
3. Harden packaging identity and include GUI/voice runtime.
4. Run native fixture validation away from the user's active desktop.
5. Record benchmark and test evidence, push increments, continue remaining parity.
