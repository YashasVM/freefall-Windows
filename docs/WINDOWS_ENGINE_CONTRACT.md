# Windows desktop worker API

Import `powerdive_windows::desktop::{self, Mode, Scope, App, Config, Event, Session}`.
The shell owns the managed brain, provider selection, disclosure and consent.
Keep one live Session on the Rust side. Start it only after consent and
verification of the managed brain. Stop and join before changing provider,
mode or scope. Never accept an arbitrary URL or process binding from the webview.

```rust
pub fn apps() -> Vec<App>;
pub fn open_local(name: &str) -> Result<(), String>;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App { pub name: String, pub pid: u32, pub start_time: u64 }
#[derive(Clone, Debug)]
pub enum Scope { Demo, Private(App), FullScreen { display: u32 } }
pub struct Config { pub brain: String, pub mode: Mode, pub scope: Scope }
// Mode::{DryRun, Guide, Background, Drive} re-exported from core.
pub fn start(config: Config, emit: impl FnMut(Event) + Send + 'static) -> Result<Session, String>;
pub fn start_with_transport<T: powerdive_client_core::transport::Transport + Send + 'static>(
    config: Config, transport: T, emit: impl FnMut(Event) + Send + 'static
) -> Result<Session, String>;
#[derive(Default)]
pub struct Options {
    pub overlays: bool,
    pub companion: bool,
    pub drive_consent: Option<DriveConsent>,
}
impl DriveConsent { pub fn for_app(app: App) -> Self; }
pub fn start_with_options<T: powerdive_client_core::transport::Transport + Send + 'static>(
    config: Config, transport: T, options: Options, emit: impl FnMut(Event) + Send + 'static
) -> Result<Session, String>;
impl Session {
    pub fn prompt(&self, text: String) -> Result<(), String>;
    pub fn confirm(&self, confirm_id: String, approved: bool) -> Result<(), String>;
    pub fn set_drawing_paused(&self, paused: bool) -> Result<(), String>;
    pub fn clear_drawings(&self) -> Result<(), String>;
    pub fn stop(&self);
    pub fn is_finished(&self) -> bool;
    pub fn join(self) -> Result<(), String>;
}
// Payloads are powerdive_client_core::protocol types, all Serialize.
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

Demo uses fixture backends and requires DryRun. Background and Drive require
Private. Display 1 is primary.
Keep App in a Rust picker cache keyed by an opaque ID or stringify start_time
for JS. Windows FILETIME loses precision as a JS number. No name fallback.

## Desktop integration

Use `start_with_options` with the managed pipe. The two existing entry points
default to all options off and reject Drive. Keep the CLI refusal. Construct a
fresh `DriveConsent::for_app(app.clone())` only after the user explicitly
approves Drive for this request, provider and exact `Scope::Private(app)`.
The Rust token is consumed by start, expires in two minutes and cannot be
serialized or cloned. Never cache consent or accept a token from JavaScript.
Keep the release gate on hosted native testing.

Tell the user to bring the target app forward within 15 seconds. The worker
waits before Ready and never activates the target. Loss of foreground stops
Drive except during a pending confirmation. The shell may focus a confirmation
on Event::Confirm. The engine releases held input first. On approval minimize
the shell so focus can return within 15 seconds and before the confirmation
deadline. The engine rechecks both before sending approval. Deny and Stop
do not wait for focus. Escape twice stops the session in every mode.

Set `overlays` for Private only. Set `companion` only with overlays enabled.
The worker owns the native windows and handles protocol commands directly.
Keep the session alive after a completed Guide task for reading time (for
example eight seconds with Stop available). Stop and join remove all marks.
The worker does not stream new observations while idle. Displaying legacy
Event::Draw text in the shell is optional.
Pause clears marks, sends a pause event and rejects drawings until resumed.
Clear and single Escape remove current marks. These controls are meaningful
only when overlays were enabled at start. Leave Drive controls in the tray
or stop Drive before activating the shell.

## What is drawn

Private sessions with overlays negotiate `draw`. They omit `draw.visible`.
Coordinates refer to the named frame and its original crop. The engine
rejects missing, stale and out-of-frame positions. An element reference
requires the matching table and a fresh read of its identity and bounds.
The window follows its app, clips marks to the selected display and requests
`WDA_EXCLUDEFROMCAPTURE` before showing any pixels. An inaccessible window
or failed capture exclusion cannot receive a mark. Windows reports password
fields through UI Automation. The renderer rejects overlapping requests and
clips decoration around protected rectangles.

The overlay accepts point, all v1 drawing lines and legacy `ink.draw`.
Success uses `observed.via = "overlay"`. A session may keep eight persistent
marks and display 24 in total. Reusing an ID replaces the drawing. Ordinary
marks fade after about six seconds. The companion follows a point, ink or a
pending safety target. The Windows animation preference controls motion.
Labels and answer cards are inert text. The renderer omits SF Symbols.

Mouse input passes through to the underlying app. A left click on an outline
or caption also dismisses that mark. Right click clears marks on that window
and leaves the app's context menu intact. The engine reports these changes,
movement, pause and resume via `draw.event`. Use Clear or Escape to avoid
clicking a control beneath a drawing.

## Opening an app or folder

Call `open_local` only after a direct user selection, with no task or review
in progress. The exact choices are Notepad, Calculator, File Explorer,
Downloads, Documents, Pictures and Desktop. They are case insensitive.
The function uses fixed Windows executables and the user's known folders.
It refuses custom paths, links, switches, network folders and reparse points.
Success means a launch request started. Refresh the picker, select a window
and obtain fresh sharing consent before starting any task.

The model never gets this launcher. In a private acting session the wire
command `open` can verify only the selected running app (`via = "app-running"`).
It cannot start a process, launch a folder, change focus or expand scope.
Guide rejects `open`. Dry-run only reports the plan.

Display or DPI changes end sharing. Restart the session with fresh consent.
A missing private layer, changed owner or a capture timeout fails the whole
frame. A background window-message result means Windows accepted the message
into its queue. Check the subsequent observation to establish the outcome.

## Headless verification

Set `POWERDIVE_PYTHON` to the Python interpreter with the brain installed.
Leave `POWERDIVE_WINDOWS_E2E` unset on a user's desktop.

```powershell
cargo test --locked --manifest-path clients/Cargo.toml -p powerdive-client-core -p powerdive-windows --lib --test desktop --test session_fake --test brain_platform --test brain_e2e --test spec
```

Run the opt-in native tests on an isolated interactive Windows runner, one
process per test. The native fixture checks decoded private pixels under
occlusion, process exit, UI Automation, capture, hooks and held-input cleanup.
