# Windows implementation checkpoint

Started: 2026-12-16 01:59:52 UTC. Deadline: 2026-12-16 13:59:52 UTC (19:29 IST).
Public repository: https://github.com/YashasVM/freefall-Windows

## Active work and ownership

- Active integration owner: primary Codex thread resumed at 2026-12-16 07:00 UTC after the clean [Neon handoff](t3-thread://v2/e10cde79-7c26-4cdd-94e7-dc4bcecb9fc8/mcp:launch:fb9b302c434b6fc44a09386a6b3976eee5ea8918966566d17710fa0fe26801a9). Parent owns integration, packaging, CI, benchmarks and commits/pushes.
- The 15-minute idle recovery schedule was re-enabled at 07:02 UTC. Existing second-round workers remain active. Follow the latest user model instructions for any new delegation.
- Prior primary thread (`codex` / `gpt-6-astra`): [Plan macOS Computer Use Windows Port](t3-thread://v2/e10cde79-7c26-4cdd-94e7-dc4bcecb9fc8/b554c82e-5cc0-4eb9-be2c-44a561516f9e) — failed at 2026-12-16 02:09:37 UTC on verified Codex usage limit exhaustion; its 15-minute idle recovery schedule (`scheduled-task:9f1674c1-1381-4dcd-98d6-1e1f9b48cd4a`) is paused.
- codex-3 / Astra 6.3: `clients/core`, Windows native source/tests; engine contract (**completed** at 2026-12-16 02:21:35 UTC; integrated in `0558c31`).
- codex-4 / Astra 6.3: `clients/windows-desktop`; desktop contract (**completed** at 2026-12-16 02:24:35 UTC; integrated in `0d37224`).
- codex-additional / Astra 6.3: Python source/tests and pyproject; Python contract (**completed** at 2026-12-16 02:26:21 UTC; integrated prior to `0d37224`).

Shared checkout. Integration owner commits/pushes coherent changes; workers do not commit.
First-round workers completed and were integrated. A second round started at
07:01 UTC: codex-3 owns native overlays/drawing and consented drive; codex-4 owns
desktop workflows, history/routines/settings and integration; codex-additional
owns voice.rs, ui/voice.ts, new speech.rs and Python voice fixes. Desktop main,
controller, bridge and manifests belong to codex-4; coordinate voice integration
through docs/WINDOWS_VOICE_CONTRACT.md. Parent owns installer validation and benchmarks.

## Verified progress

- **Second-round drive increment (`89676a6`)**: per-app, expiring, single-use desktop drive consent; foreground wait, takeover stop and held-input cleanup. All native tests, including the two new drive cases, passed in hosted Windows port run `49740879638`. This is fixture validation, not a claim about every Windows application or elevation level.
- **Native benchmark harness**: identical capture/UI Automation harness builds against upstream and the port; one shared fixture, cold/warm separation, 20 measured attempts, independent fixture acknowledgment, forward/reverse order and failure-preserving reports. Local build/test validation only until hosted reports arrive. No model-level or Skydive result is implied.
- **Installer lifecycle validation**: isolated workflow `49740758257` is building the full desktop/local-speech MSI. Install, actual WebView2 offline demo, repair, upgrade, downgrade refusal and uninstall checks are implemented but not yet verified.
- **Windows engine (`0558c31`)**: `clients/windows/src/desktop.rs` + `docs/WINDOWS_ENGINE_CONTRACT.md` (`start_with_transport`, prompts, cancellation, app selection, typed events), expiring request-specific confirmations with replay protection, hardened input/foreground/held-input/capture/display/UIA security, and 5 opt-in native E2E tests (including same-name process occlusion + decoded JPEG pixels + process exit). Rust 1.98.1 `cargo fmt --check`, `cargo clippy -- -D warnings`, and all headless tests passed.
- **Python brain, ACLs, Codex trust & speech portability**: Windows `%LOCALAPPDATA%\Freefall\brain` data root (preserving existing `~/.freefall`), `pywin32` protected-DACL ACL checks, native `codex.exe` trust checks (refusing scripts/reparse points/API-key-only implicit billing), local speech readiness, and `docs/WINDOWS_PYTHON_CONTRACT.md`. Windows pytest broad suite: 2,483 passed (21 skipped, 1 interactive deselected); `python-windows`, `python-ubuntu`, and `python-macos` CI jobs all succeeded on `0d37224`.
- **Windows Tauri 2 desktop shell (`0d37224`)**: `clients/windows-desktop/` + `docs/WINDOWS_DESKTOP_CONTRACT.md` with tray/single-instance handling, app-specific disclosure & consent, Credential Manager storage, private inherited-pipe Python child supervision (`bridge.py`), one-shot confirmations, and local voice dictation (`voice.rs` / `ui/voice.ts`). Verified: `npm run build`, 4 Vitest UI tests, `ruff check/format` on `bridge.py`, Rust 1.98.1 `cargo fmt`, `cargo clippy -- -D warnings`, 11 unit tests, and 3 real-brain private-pipe E2E tests (`private_brain_roundtrip`, `managed_demo_stop_restart_and_clear`, `local_catalog_over_private_pipe`).
- **Isolated real-desktop Windows E2E CI**: `Windows port` run `49701780791` and cross-platform `CI` run `49701780907` on `0d37224` passed all 5 real native Windows desktop E2E tests on `windows-latest` (`full_screen_capture_sends_the_primary_display`, `drive_holds_are_tracked_released_and_kept_on_the_target`, `the_hooks_see_the_users_escape_twice_and_ignore_the_agents`, `private_background_session_types_and_presses_through_ui_automation`, `private_pixels_stay_with_the_selected_instance_under_occlusion_and_exit`), plus `rust-ubuntu`, `rust-macos`, `linux-e2e`, `swift`, `install`, `lint`, `schema`, `audit`, `leak-scan`, and `gitleaks`.
- **Full-payload WiX 5 Desktop MSI built and verified**: `Freefall-Windows-0.2.0-x64.msi` (SHA-256 `8CB871AA339DEC385D1B028D0AB435CDBAE7601FBB419EB79484A4E8A18314F1`, unsigned preview) bundling `bin\freefall-windows.exe`, `freefall-desktop.exe`, standalone CPython 3.12.16 + `freefall[voice]` + `pywin32==312`, WebView2 launch condition, Start Menu shortcut, and fork-distinct `UpgradeCode`. Verified zero build-machine path leaks and passed `verify-msi.ps1 -ExpectDesktop` (COM metadata/LaunchCondition/Shortcut checks, `msiexec /a` extraction, isolated `-I -B` and `-B` `pywin32`/brain imports, and a real offline fake-brain dry-run between the extracted bundled brain and extracted CLI).
- **Benchmarks**: Offline baseline (`benchmarks/results/windows-port-integrated.json` vs `benchmarks/results/windows-initial.json`) shows parity within noise (`first_command_ms` median `5.595 ms` [-0.57%], `complete_ms` median `20.559 ms` [+0.23%], `instant_us` median `4.130 us` [+0.17%], `parse_and_map_us` median `8.440 us` [-2.77%]). Local 6-task desktop benchmark fixture (`benchmarks/fixture.html`, `benchmarks/test_fixture.cjs`) passes headless Edge/Playwright checks (fixture validation only; no agent scores recorded).
- **CI & workflow security**: Fixed `zizmor` findings (`persist-credentials: false` in `windows-port.yml`, `actions/setup-node@v7.2.0` with `package-manager-cache: false` in `windows-port.yml` and `release.yml`), added Windows desktop CI job to `windows-port.yml`, and verified `zizmor` (`No findings to report`) and `scripts/ci/gate.py` (`pins`, `leaks`, `conflicts`, `workflows`: all OK).

## Remaining interactive / release validation

1. Clean Windows VM interactive MSI install, upgrade, repair, downgrade refusal, and uninstall (`msiexec /i`).
2. Interactive desktop validation on an isolated workspace/VM: tray, WebView2 focus, mixed DPI, keyboard/screen-reader accessibility, live microphone recording/model download, native guide drawing overlays, and drive-mode consent enablement.
3. Matched live desktop agent trials on `benchmarks/fixture.html` (and real macOS/Skydive comparisons when access is available).
4. Code signing and timestamping before publishing any signed release (preview MSI remains unsigned).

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
