# Windows desktop worker API

Import `freefall_windows::desktop::{self, Mode, Scope, App, Config, Event, Session}`.
The shell owns the managed brain, provider selection, disclosure and consent.
Keep one live Session on the Rust side. Start it only after consent and
verification of the managed brain. Stop and join before changing provider,
mode or scope. Never accept an arbitrary URL or process binding from the webview.

```rust
pub fn apps() -> Vec<App>;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App { pub name: String, pub pid: u32, pub start_time: u64 }
#[derive(Clone, Debug)]
pub enum Scope { Demo, Private(App), FullScreen { display: u32 } }
pub struct Config { pub brain: String, pub mode: Mode, pub scope: Scope }
// Mode::{DryRun, Guide, Background, Drive} re-exported from core.
pub fn start(config: Config, emit: impl FnMut(Event) + Send + 'static) -> Result<Session, String>;
pub fn start_with_transport<T: freefall_client_core::transport::Transport + Send + 'static>(
    config: Config, transport: T, emit: impl FnMut(Event) + Send + 'static
) -> Result<Session, String>;
impl Session {
    pub fn prompt(&self, text: String) -> Result<(), String>;
    pub fn confirm(&self, confirm_id: String, approved: bool) -> Result<(), String>;
    pub fn stop(&self);
    pub fn is_finished(&self) -> bool;
    pub fn join(self) -> Result<(), String>;
}
// Payloads are freefall_client_core::protocol types, all Serialize.
#[derive(Debug, Clone)]
pub enum Event {
    Ready(SessionCreated),
    Task(TaskUpdated),
    Label(LabelUpdated),
    Say(Say),
    Draw(InkDraw),
    Confirm(ConfirmRequest),
    ConfirmClosed { confirm_id: String },
    Result { cmd_id: String, ok: bool, error: Option<String> },
    Error(String),
    Stopped,
}
```

Use `start_with_transport` for private inherited pipes. It ignores config.brain.
The separate `start` function supports local WebSocket development. A loopback
address alone does not establish ownership of the listening process.
The host transport should honor receive timeouts and bound write latency.
The callback runs on the session thread. Forward events promptly. Avoid
waiting for user input or locking a mutex held across join. Startup errors
after spawn produce Error followed by Stopped. Ready follows the first frame.
Dropping Session requests stop. Stop is nonblocking. Join on a worker thread.
Prompt and confirm enqueue commands. Only one prompt may run at a time.
Reply once to the exact pending confirm_id on the originating Session.
Dismiss on ConfirmClosed or Stopped. Late and mismatched replies never approve.
ConfirmRequest includes confirm_id, cmd_id, summary and countdown_s.
The engine caps each deadline at 60 seconds. When the brain supplies a cmd_id,
the corresponding command consumes the approval once and only in the same
session, mode and capture scope. A repeated ID or conflicting prompt is denied.
InkDraw includes shape, params, color and ttl_ms (legacy ink.draw only).
Treat user and brain strings as text and avoid logging them.

Demo uses fixture backends and requires DryRun. Drive is disabled pending
native validation. Background requires Private. Display 1 is primary.
Keep App in a Rust picker cache keyed by an opaque ID or stringify start_time
for JS. Windows FILETIME loses precision as a JS number. No name fallback.

Display or DPI changes end sharing. Restart the session with fresh consent.
A missing private layer, changed owner or a capture timeout fails the whole
frame. A background window-message result means Windows accepted the message
into its queue. Check the subsequent observation to establish the outcome.

## Headless verification

Set `FREEFALL_PYTHON` to the Python interpreter with the brain installed.
Leave `FREEFALL_WINDOWS_E2E` unset on a user's desktop.

```powershell
cargo test --locked --manifest-path clients/Cargo.toml -p freefall-client-core -p freefall-windows --lib --test desktop --test session_fake --test brain_platform --test brain_e2e --test spec
```

Run the opt-in native tests on an isolated interactive Windows runner, one
process per test. The native fixture checks decoded private pixels under
occlusion, process exit, UI Automation, capture, hooks and held-input cleanup.
