# Freefall Windows port plan

Status: architecture audited; implementation plan, not a completed desktop port.
Baseline: upstream `walidboulanouar/freefall` commit `736c837` (0.2.0).
Repository: https://github.com/YashasVM/freefall-Windows
Audit date: 2026-12-16.

## What we are building

A Windows desktop version with the macOS app's useful capabilities: tray UI,
text and voice requests, local or hosted models, background and consented drive
actions, guide overlays, a companion, settings, history, routines and an installer.
Keep the upstream MIT license and attribution, Python brain, protocol and native
Rust Windows backend. The existing Windows preview is a foundation, not feature parity.

Initial release target: Windows 11 x64. Validate Windows 10 compatibility separately
before claiming it; ARM64 requires its own dependency, packaging and runtime matrix.
Windows Graphics Capture's desktop window API has a Windows 10 1903 API minimum,
which alone does not establish compatibility of the entire application.

## How the existing system works

1. The client captures timestamped frames and accessibility elements. The brain
   receives these over a loopback WebSocket using `protocol/freefall-protocol.v1.json`.
2. Text, microphone transcripts or a realtime provider supply the user's request.
3. Common commands use `src/freefall/instant.py` without a planner request.
4. `src/freefall/brain/loop.py` streams model output into commands. A complete line
   can execute while the model is still generating subsequent lines.
5. A separate decision backend answers short questions. Local safety rules remain
   in force; generated actions pass through the safety gate and client mode checks.
6. The client performs the action, reports its result, and sends fresh observations.
   Stale plans, interruption and held-input cleanup are part of this loop.

Speed comes from streaming, overlapping work, frame filtering, warm connections,
instant commands and small decision requests. It does not require one proprietary
macOS-only Freefall model. Preserve these paths and measure each stage separately.

## Windows architecture decision

Use a new Tauri 2 desktop shell with local TypeScript UI, backed directly by the
existing Rust crates. Keep capture, UI Automation, input, secrets, audio and process
management in Rust. Use native nonactivating Win32 windows for overlays so the
companion and guide do not steal focus. Python remains a bundled child process.

Proposed layout:

```text
clients/windows-desktop/   local UI, Tauri host, settings and lifecycle
clients/windows/           Windows capture, UIA, input and native overlays/audio
clients/core/              shared session, protocol, consent and cancellation
src/freefall/              planner, decider, voice engines, safety and history
benchmarks/                reproducible measurements and comparison contracts
```

The shell communicates with a session worker through typed events and narrowly
scoped commands. Never give the web UI arbitrary shell execution or direct input
injection. Keep screenshots and secrets out of UI logs. Start the managed brain
without a console window; check readiness, ownership and port conflicts; stop its
children on exit using Windows process supervision. Validate the existing local
connection authentication/origin policy before exposing new controls.

Tauri reuses Rust without a new C ABI or .NET process bridge. WPF remains a fallback
if the initial focus/accessibility prototype fails. A raw Win32-only settings UI
would add considerable UI work. Prototype tray, keyboard navigation, screen reader,
mixed DPI and overlay exclusion before locking in the shell. Pin chosen dependency
versions and retain the current WiX 5 packaging pipeline; do not silently substitute
Tauri's generated installer for the existing bundled-brain installer.

## Feature mapping and remaining work

| macOS capability | Windows implementation or replacement | Current state / next work |
|---|---|---|
| SwiftUI menu bar and onboarding | Tauri tray/popover/settings | New shell; single instance, startup option, disclosure, demo, retry |
| ScreenCaptureKit | Windows.Graphics.Capture + D3D11 + WIC | Present; validate freshness, resizing, ownership and capture loss |
| Private app capture | Per-window capture composited on black | Present; app picker must identify process instance, not just name |
| AX accessibility | Windows UI Automation | Present; filter ownership before reading values; recheck secure state |
| Background actions | UIA patterns then supported target messages | Present with limits; never claim queued messages prove completion |
| Drive actions | Tagged SendInput + low-level input hooks | Backend present; CLI deliberately refuses drive pending consent/tests |
| Safety confirmation | Asynchronous request-specific dialog | Replace static approve/deny with expiry, cancellation and scope binding |
| Retina/multiple displays | Per-monitor DPI v2, physical-pixel mapping | Refresh display topology; invalidate old coordinates on changes |
| Companion, flight, guide/drawing | Native transparent overlay windows | Port geometry/animation; no focus theft; exclude overlays from capture |
| Microphone and push-to-talk | Windows audio capture + global shortcut | Add device selection, streaming PCM, partial transcripts and cancellation |
| Spoken replies | Windows speech/audio output | Handle incoming audio, local speech and interruption; default off |
| Live mode | Existing Python realtime adapters + client media | Implement negotiated audio/display capabilities and reconnection |
| Keychain | Windows Credential Manager + per-user ACLs | New storage integration; no API keys in plain configuration |
| ChatGPT-plan provider | Trusted Windows Codex executable | Replace POSIX ownership checks with Windows trust/ACL checks |
| App/folder opening | Validated Windows application/path launch | Implement explicit supported commands without generic shell fallback |
| History, routines, memory, app notes | Existing brain storage + new UI | Consume task events; Windows paths/ACLs; cancellation and replay |
| Local speech models | ONNX Runtime, opt-in verified downloads | Bundle supported Windows wheels; MSI currently installs base deps only |
| DMG/updater | WiX MSI + signed Windows update channel | Extend existing packaging; own app identity and update trust keys |
| Diagnostics/MCP/CLI | Existing Python and Rust entry points | Remove Mac-specific assumptions and named Windows test skips |

## Models and assets

- Planner and decision HTTP adapters are reusable. Offer an explicit fake/demo
  planner and local decider for offline testing; do not imply a cloud planner is free.
- Dexter is optional: its client already speaks to a separate server. MLX is the
  Mac hosting path, not a Windows dependency. First validate a compatible GPU
  server, potentially on the Linux host after checking its hardware. Do not assume
  the host has a GPU or that the model is accurate on Windows UI. Keep Dexter off
  by default until task success, latency and private-frame handling are measured.
- A native Windows inference port or Windows-specific training is a separate
  research milestone. Start with UIA elements and the existing vision planner.
  Collect consented, non-sensitive Windows evaluation fixtures before deciding
  whether retraining is needed; no unverified custom-weight promise.
- Reuse suitable MIT artwork and reconstruct vector companion/onboarding geometry
  from Swift. Replace SF Symbols with licensed Windows-compatible icons; produce
  ICO/tray sizes, high-contrast, dark/light and reduced-motion variants.
- Keep speech weights opt-in, revision/hash checked, removable and per-user.
  Retain model-specific attribution; distinguish UI art licenses from model licenses.

## Implementation sequence and acceptance gates

### 0. Establish and preserve the baseline

Create the public repository, retain upstream history, and push completed changes.
Record reproducible build commands, tool versions and benchmark artifacts. Audit
the Windows skips in `tests/conftest.py`; each needs a fix or a documented unsupported
capability. Add a PowerShell developer entry point instead of requiring POSIX Make.

Observed here: `cargo check --manifest-path clients/Cargo.toml -p freefall-windows
--locked` passed. `cargo test --manifest-path clients/Cargo.toml -p
freefall-client-core -p freefall-windows --lib --locked` passed 68 tests (24 + 44).
These are not proof of working real-desktop capture, full input injection or MSI.

### 1. Harden and validate the Windows engine

Revalidate target/foreground between input dispatches; make waits cancellable.
Handle partial SendInput, lost focus, process exit and stop by releasing held input.
Check UIA ownership before values, and password/identity again before actions.
Invalidate stale/closed capture streams; define failure of any private window layer.
Handle DPI initialization failures, display changes, monitor migration and negative
coordinates. Check background coordinate conversion and HWND ownership per action.
Bound UIA calls so an unresponsive application cannot block stop handling.

Gate: run the actual `clients/windows/tests/e2e_windows.rs` fixture on an isolated
interactive desktop; verify it executed rather than skipped. Test unrelated-window
occlusion, app restarts, same-name processes, secure fields and decoded output pixels.
Do this only on workspace 5 or 6 without moving the user's focus or touching 1–4.
If focus-driving tests cannot satisfy that constraint, use an isolated Windows VM.

### 2. Deliver a usable desktop dry-run

Build shell, single-instance tray, managed brain, app picker, provider/model setup,
credential storage, onboarding, sharing indicator, text requests and fake demo.
Capture starts only after disclosure/consent. Add stop and clear errors for missing
models, credentials, permissions and disconnected brain. Do not allow an unrelated
process on the configured port to be mistaken for the managed brain.

Gate: clean startup, offline demo, settings persistence, restart/reconnect and dry-run
on the selected app; zero injected input. Validate keyboard and screen-reader access.

### 3. Deliver interactive automation and guidance

Implement per-request confirmation with exact request IDs, expiry and cancellation.
Support background actions, guide pointer/drawing, app opening and observable task
results. Enable desktop drive only after explicit session consent and native tests.
Keep headless confirmation denial. Renew consent on provider/sharing-scope changes.

Gate: double Escape, takeover, interrupted drags, held modifiers, non-US layouts,
Unicode, foreground loss, desktop lock and brain crash all stop safely. Treat UAC
secure desktops and higher-integrity apps as unsupported; never silently elevate.
Windows restricts SendInput across integrity levels; this is a platform limitation.

### 4. Complete voice, models and app parity

Add push-to-talk, microphone selection, PCM streaming, languages, local STT, streamed
replies and barge-in. Add Live only with working capability negotiation, and preserve
local-only speech restrictions. Finish companion, history, routines, app notes, memory,
model downloads and diagnostics. Resolve Windows Codex executable trust before
enabling the ChatGPT-plan provider. Match Swift protocol fixtures where meaningful.

Gate: device unplug/replug, silence, partial speech, cancellation, model download
failure, offline operation and privacy settings; no stale command after stop.

### 5. Ship and measure

Extend MSI with GUI, Start menu, brain, optional speech runtime and WebView2 handling.
Use a distinct Windows-port application/upgrade identity so this fork cannot
unintentionally replace an upstream installation. Pin/hash the bundled Python and
wheels. Test install, upgrade, repair, downgrade refusal and uninstall on a clean VM.
Retarget release URLs and update verification to this repository before release;
never reuse upstream private signing material. Sign/timestamp executables and MSI
when signing credentials are available; label unsigned previews honestly.

Gate: clean machine with no development Python/Rust, required Windows CI artifacts,
verified update hashes/signatures, published test matrix and benchmark results.

## Benchmark strategy

Keep three distinct result classes: offline pipeline microbenchmarks, real desktop
task trials, and attributed vendor results. Never compare parser microseconds to an
end-to-end model click. Track first action, total completion, median/p95, success,
timeouts, wrong actions, interruption latency and the existing six timing stages.
Record model/tier, resolution/DPI, hardware, app version, mode, network and cold/warm
state. Compare upstream and port with the same model/settings and task fixtures.

The benchmark work added alongside this plan supplies an offline baseline runner,
a common task manifest and validated trial comparison tooling. Real Skydive and
macOS Freefall runs remain pending access to those applications and a Mac. Published
claims are context only; they are not measurements taken on this machine.

Preserve first-run JSON results as the baseline. Set performance regression limits
only after repeated stable measurements establish noise. Never trade away stop,
privacy, correctness or task success for a faster number.

## Parallel work after the plan

Use distinct file ownership and dependency order across four Codex accounts:
engine/tests, desktop shell/assets, Python/voice/provider portability, and integration/
packaging/benchmarks. Use Astra 6.3 per the latest request, never Sol. Engine and UI
can progress together after agreeing on session events; drive and release depend on
their validation gates. Commit and push each coherent tested increment for backup.

## References

- Local sources: `clients/windows/README.md`, `clients/core/src/session.rs`,
  `clients/core/src/runner.rs`, `src/freefall/server/session.py`, `app/Sources/`,
  `tests/conftest.py`, and `clients/windows/packaging/`.
- [Tauri architecture](https://v2.tauri.app/start/) and
  [Windows distribution](https://v2.tauri.app/distribute/windows-installer/).
- [Windows capture API requirements](https://learn.microsoft.com/en-us/windows/win32/api/windows.graphics.capture.interop/nf-windows-graphics-capture-interop-igraphicscaptureiteminterop-createforwindow).
- [SendInput integrity restrictions](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput).

TL;DR: complete and validate the existing Windows engine, add the desktop experience,
then ship a measured installer. No Windows-specific custom model is required to start.
