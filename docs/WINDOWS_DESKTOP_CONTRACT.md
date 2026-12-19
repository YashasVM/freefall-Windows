# Powerdive desktop

The Tauri 2 host is an independent Cargo workspace in `clients/windows-desktop`.
Build on Windows x64 with MSVC, Windows SDK, Rust 1.92+, Node 22.12+ and WebView2.
The UI and app mark are local. No dev server is required.

```powershell
Set-Location clients/windows-desktop
npm ci
npm run build
npm test
cargo clippy --all-targets --locked -- -D warnings
$env:POWERDIVE_DESKTOP_PYTHON = (Resolve-Path ../../.venv/Scripts/python.exe).Path
cargo test --locked -- --include-ignored
cargo build --release --locked
```

For a source launch, set the interpreter variable above to a Python environment
with Powerdive, its base dependencies and pywin32 installed. Use
`cargo run --locked` only on an interactive test desktop. Release builds ignore
the override. Package `target/release/powerdive-desktop.exe` beside
`brain/python/python.exe` at the install root. The host embeds the local UI and
Python adapter. Run `npm run icons` to regenerate ICO and SVG assets from the
project's MIT-licensed mark.

## Getting started

**Quick start** explains the sharing modes. Choose **Review sample** to inspect
the offline request. Only **Run sample** starts it. The sample always uses a
scripted offline planner, fixture backends and Dry run. It never captures a real
window, loads saved context or sends input.

Choose **Quick Commands** to open apps, control windows, scroll or activate visible links locally by typing or speaking. See [window and page commands](WINDOWS_VOICE_CONTRACT.md#window-and-page-commands).
Open requests match a known alias or a single Windows Apps folder entry.
T3 Code and its spoken variants use the installed executable directly without
opening Windows Search.
Close requests match a single window by executable name or alias and send
WM_CLOSE. Save prompts remain under user control. No screenshots or commands
go to a planner in this mode.

For cross-app voice requests, [hands-free desktop](WINDOWS_VOICE_CONTRACT.md)
grants a session on the selected desktop. The primary display is the default. Final voice transcripts are bound to the active listening session. A typed
desktop task instead requires its own explicit Drive review, with the microphone off. App-specific consent cannot
authorize desktop sharing.

For tasks inside a window, select a planner in **Settings**, then choose a visible app.
The ChatGPT option uses the signed-in native Codex CLI. **List Codex models**
reads the profile's cached vision models. GPT-6 Luna requests Fast priority.

**Open app or folder** can ask Windows to open Zen Browser, Notepad, Calculator, File Explorer,
Downloads, Documents, Pictures or Desktop before a session. It accepts only
those fixed choices. A launch request does not prove a window appeared.
Refresh and select the intended process. The picker omits window titles.
Rust keeps the PID and process creation time. A refresh invalidates all
picker IDs and a new review is required. There is no full-display fallback.

- **Dry run** previews commands without posting input. A real selected app
  still shares screenshots and accessibility text with its planner.
- **Guide** gives instructions and can draw over the selected app. The host
  keeps the session available for eight seconds after completion to let you
  read marks. **Pause drawings** clears marks and blocks new ones until
  resumed. **Clear marks** or a single Escape removes current marks.
  The optional on-screen companion starts off.
- **Background** can click and type in the chosen application.
- **Drive** uses the system pointer and keyboard. A separate, initially
  unchecked permission is required on every review. After approval, Rust
  issues a single-use token for that exact app instance. The shell minimizes
  when the engine starts. Bring the target forward within 15 seconds. During
  an action confirmation the shell may come forward. After approval return
  to the target within 15 seconds and before the original deadline. Other
  focus loss ends Drive. Open the minimized window to see the result.

Guide and Background require a real model and a private app selection.
Desktop Drive can also control one selected monitor or all connected displays.
The desktop planner receives screenshots plus foreground control labels.
The input target list for typed tasks restricts direct input to selected running
processes. Other visible windows remain in screenshots. The list does not
isolate files or constrain indirect changes made by the selected apps.
Selecting a private app still restricts capture to that app.
After a change, the selected model can receive a fresh screenshot for a
read-only verification call, including for reviewed saved routines.
A review binds the request, app, provider, mode and any saved plan for two
minutes. **Cancel** discards it. Background and Drive ask only for actions
flagged for confirmation. Each prompt is bound to its run, ID and deadline and
defaults to Deny. A successful posted command means Windows accepted it.
Check the resulting app state to establish the outcome.

Use **Stop** or the tray to end a task. Two Escape presses also stop an active
engine session. Elevated apps may block shortcuts. Closing the window stops
the task and hides the window. The tray reopens the app or quits it.

## Providers and credentials

The model selection, privacy flags and companion preference live in
`settings.json` under the application's local data directory. Older settings
load with history, saved context and the companion off. Voice preferences
are separate. Hosted API keys use per-user Windows Credential Manager
entries. The native API reports only whether a key is present. Enter a new key
to replace it or use **Remove saved key** to forget it.

- Ollama, LM Studio and vLLM use fixed local endpoints. **List local models**
  requests the server's model IDs. Select a model that accepts images.
- OpenAI, Anthropic, Gemini, OpenRouter and Vercel AI Gateway use their
  configured built-in service addresses. For OpenRouter and Vercel,
  **Load public vision models** fetches IDs with image and tool support.
  Catalog requests carry no key, prompt or app data.
- **ChatGPT plan via Codex** requires a trusted native Windows Codex install
  and a ChatGPT sign-in. **Check Codex sign-in** checks installation and
  login only. The host repeats this check in the isolated session and waits
  for a restricted app-server connection with MCP disabled and a ChatGPT
  account before capture. It refuses API-key-only sign-in. Use `default`
  for the account model. See [the trust checks](WINDOWS_PYTHON_CONTRACT.md).
  This option uses the standard user profile. The host accepts no executable
  paths or custom provider URLs.

## Library and privacy

Open **Library** to manage saved content. Review disclosures list enabled
sharing options. Storage and sharing are independent except that sharing
recent requests requires history to remain enabled. Avoid saving secrets.
Common credential patterns are rejected, but arbitrary private text can still
be stored. Files are protected by Windows access controls and are readable
by the owner. They have no additional application-level encryption.

- **History** starts off. Enabling it retains up to 100 user-started requests
  accepted by the brain, including samples, with their app, mode, provider,
  time, status and command counts. No screenshots, raw commands, replies,
  audio or error details are included. **Use as draft** resets the mode to
  Dry run and requires review. Turning history off stops future writes and
  disables recent-request sharing. Delete individual entries or all history
  in Library. **Clear last task** clears the task view only.
- **Memory** stores up to 1,500 characters of explicit preferences. Enable
  sharing them in Settings. The separate recent-request switch includes up
  to 12 earlier user requests across apps, up to 200 characters each,
  excluding samples and routine invocations. Combined memory is capped at
  2,000 characters and delivered via `memory.set` as untrusted context.
- **App notes** uses the same store as `powerdive notes`. Add up to five
  single-line notes per app, 200 characters per note and ten apps total.
  Remove an app's notes or clear the entire store. Enabling sharing includes
  only notes matching the selected app. App names ignore case and a trailing
  `.exe` or `.app`. These notes are shared across instances with that name.
- **Routines** stores up to 32 named plans. **Save routine** appears only
  for an eligible completed user task with a brain-provided candidate and
  no reported command failures. Inspect the app, goal and steps before saving.
  Rename a routine or edit its goal. A changed goal discards all recorded
  actions and hands the new request to the planner. Select an app instance
  and mode in Library, or type or dictate `Run <name>` while that app is
  selected. Review the plan before each run. Only the chosen routine is
  registered via `routines.set` after the capability handshake. Explicit
  replay requires an exact match via `routine_only`. Guide cannot replay.
  The brain resolves controls on the live screen and checks every action.
  Unmatched steps may hand the request to the planner. A denied or uncertain
  action can stop the run. See [the routine protocol](../protocol/README.md).

The private data directory defaults to `%LOCALAPPDATA%\Powerdive\brain`.
An existing `%USERPROFILE%\.powerdive` takes precedence. The desktop uses the
brain's TaskStore with a separate `desktop.sqlite3` for history, preferences
and routines. App notes live in `app-notes.json`. Storage operations run in
credential-free helpers and validate Windows file permissions. Clearing
history leaves preferences, notes and routines intact. Closing the app during
a write can prevent the most recent task from appearing in history.

## Managed process and validation

Each request uses a new supervised Python process. Rust connects the
[engine worker](WINDOWS_ENGINE_CONTRACT.md) with `start_with_options` to the
brain's `Hub.websocket` over inherited pipes. There is no TCP listener, MCP
control channel, token file or shared port. The packet format is one kind
byte (1 UTF-8, 2 binary), a big-endian u32 length and at most 8 MiB of data.
The first private packet selects the service. A planner session receives only
the selected credential, with no inherited provider keys, endpoint overrides,
proxy settings or standalone Powerdive configuration. Decisions run locally
and session logs stay off. A kill-on-close Windows Job Object supervises the
process tree. Cancellation, failures and transport loss require fresh review.

See [Windows voice](WINDOWS_VOICE_CONTRACT.md) for on-device recognition,
provisional text, optional push-to-talk and spoken replies, including model
installation, privacy and unsupported Live audio.

The headless checks above include fixture-only private-pipe replay, storage
in a temporary user profile, cancellation and restart. For the adapter,
permission and routine checks run the following from the repository root.

```powershell
.venv/Scripts/python.exe -m pytest clients/windows-desktop/tests/test_bridge.py tests/test_routine_steps.py tests/test_routines.py
```

Validate the tray, WebView2 focus, keyboard and screen-reader behavior,
credential persistence, app launches, mixed DPI, drawing, real microphone
and speaker use, provider sign-in and live actions on an isolated interactive
desktop. Leave `POWERDIVE_WINDOWS_E2E` unset on a user's active desktop.
