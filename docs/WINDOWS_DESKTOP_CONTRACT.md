# Freefall Windows desktop

The Tauri 2 host is an independent Cargo workspace in `clients/windows-desktop`.
Build on Windows x64 with MSVC, Windows SDK, Rust 1.92+, Node 22.12+ and WebView2.
The UI and app mark are local. No dev server is required.

```powershell
Set-Location clients/windows-desktop
npm ci
npm run build
npm test
cargo clippy --all-targets --locked -- -D warnings
$env:FREEFALL_DESKTOP_PYTHON = (Resolve-Path ../../.venv/Scripts/python.exe).Path
cargo test --locked -- --include-ignored
cargo build --release --locked
```

The Python integration tests require a virtual environment with Freefall
and its base dependencies installed. They use in-memory fixtures only. For a
source launch, set the environment variable above and use `cargo run --locked`.
Release builds ignore the override. Package `target/release/freefall-desktop.exe`
beside `brain/python/python.exe` at the install root. No Tauri bundle or separate
web assets are required. Run `npm run icons` to regenerate ICO and SVG assets
from the project's MIT-licensed mark.

## Request lifecycle

- The sample workspace always uses a scripted offline planner and fixture
  backends in dry run. No live windows or desktop controls are used.
- The picker lists visible app instances without window titles. Rust holds
  the process ID and creation time. Refresh invalidates all picker IDs.
  There is no full-display fallback. The engine rechecks identity before capture.
- A review contains an immutable request, process, mode and provider. It lasts
  two minutes and is consumed once. Background is available only with a real
  model on one selected app. Drive stays disabled. The UI cannot submit raw
  input, execute commands, name executables or change service endpoints.
- Each request gets a fresh supervised Python process. The Rust host connects
  [the engine worker](WINDOWS_ENGINE_CONTRACT.md) via `start_with_transport`
  to a private instance of Python's `Hub.websocket` over inherited pipes.
  No TCP listener, MCP control channel, token file or shared port is created.
  The adapter uses a one-byte kind (1 UTF-8, 2 binary), a big-endian u32 byte
  length and up to 8 MiB of data. The first private packet selects the provider.
  Rust checks the child readiness response before launching the engine.
- A Windows Job Object with kill-on-close supervises the process tree.
  Closing the window stops any task and hides the UI. The tray reopens it,
  stops the current task or quits. Each session ends on completion, error,
  cancellation, timeout or loss of its transport. Restart requires a new review.
- Background confirmations are bound to one run and one confirmation ID, expire
  on a monotonic clock and default to Deny. The engine independently checks the
  deadline and target. The host never turns confirmations off.
- Settings JSON under the app's local data directory contains only the provider
  and model ID. Online keys use per-user Windows Credential Manager entries.
  The selected key enters the isolated child over its pipe. It is never returned
  by the native API. The child excludes inherited credentials, endpoint overrides,
  user configuration and proxy settings. Decisions use the local backend.
- UI state holds the last request, replies and result counts in memory. Clear
  removes the task. A successful posted command does not prove the app acted.
  Guide displays replies and legacy drawing instructions in the task view.
  Native guide overlays depend on engine support.

## Local dictation

Use the microphone button to choose a Windows input device and an on-device
model. Local speech requires Python 3.12 or 3.13 and the `local-stt` extra.
The controller exposes a fixed catalog of Parakeet v3, Canary 180M Flash and
Whisper Small or Turbo. Download and removal are explicit user actions. Downloads
use the existing Python model catalog, pinned revisions and SHA-256 checks.
No model weights are included with the desktop executable.

Click Start recording and then Transcribe, or hold Space on Start recording.
Recording ends at 30 seconds. Losing window focus cancels capture. Tray Stop,
window close or Cancel discards the operation. The WASAPI stream runs in Rust,
which mixes audio to mono signed PCM16 in memory. A separate credential-free
child receives the recording with its original sample rate over a private pipe.
It uses `local_speech.LocalTranscription` directly so dictation does not start
a planner session. The transcript becomes an editable draft. After review,
an online planner may receive that text and the selected app's observations.
There is no global shortcut, streaming partial transcript or Live audio here.

## Validation scope

Headless tests cover stale selections, settings, expiry, malformed transport
frames, offline planner exchange, zero fixture input, stop, restart, UI events,
speech catalog discovery, synthetic PCM conversion and editable draft handling.
Validate WebView2 launch, focus, tray, DPI, keyboard and screen-reader behavior,
credential persistence, real app capture, model installation, recognition and
microphone interruption on an isolated interactive desktop.
