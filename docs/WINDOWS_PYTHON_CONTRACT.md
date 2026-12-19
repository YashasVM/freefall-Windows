# Windows brain and speech integration

## Desktop

Use the private transport in [the desktop contract](WINDOWS_DESKTOP_CONTRACT.md).
The host owns the child process, capture consent, credentials, audio devices and
window selection. Python's `Hub(cfg).websocket(pipe)` consumes protocol v1. The
adapter supplies `request.path == "/v1/session"`, asynchronous `recv`, `send`,
`close` and asynchronous iteration. Keep stdout exclusively for framed messages.
Close the pipe on stop and supervise the entire child process tree.

Construct `Config` directly with an approved provider, `decider="local"`,
`log_sessions=False` and `app_notes=False` unless the user opts in. Set
`cfg.set_key_env(vendor, "DESKTOP_PROVIDER_KEY")` for the chosen hosted planner
only. Never include credentials in command lines, settings files or logs.
Standalone configuration files and environment overrides are unnecessary in
the managed process. Set `platform="windows"` in `session.create`. Background
mode acts within a single shared target. Its prompt favors UI Automation
elements and visible controls and avoids modifier shortcuts and app switching.
Advertise `draw` only when the client handles the full drawing protocol.

## Speech

* Set `cfg.stt` explicitly before accepting audio. For offline testing use
  `fake:search`. For on-device recognition choose `parakeet:v3`,
  `canary:180m-flash`, `whisper:small` or `whisper:turbo`. Check
  `audio.local_speech.problem(spec)` and call `preload(spec)` only for a ready
  model. Set `cfg.stt_language` with `audio.stt.normalize_language(code)`.
* `whisper-local` speaks to a loopback Whisper server, by default
  `http://127.0.0.1:8178/v1`. It refuses remote names, redirects and proxies.
  Local models and this server report `session.created.data.voice_local=true`
  and block cloud Live audio. A hosted planner can still receive the transcript
  and shared frames. Disclose that separately.
* Send mono signed PCM16 little-endian at 24 kHz. Each binary packet begins
  with `struct.pack(">BdI", 2, seconds, sequence)`. Use kind 1 for JPEG frames.
  Finish push-to-talk with `input.audio.end`. The 120-second limit applies to
  the whole recording. Silence, empty audio, overlapping recordings and
  transcription failures produce errors. `computer.input.nack` cancels the
  current task and transcription and clears buffered audio. Wait for a new
  capture before resuming. Push-to-talk transcribes on release. Streaming
  partial transcripts and audio playback require separate client integration.
* The optional `local-stt` dependencies use Python 3.12 or 3.13. Model weights
  are separate. Run `powerdive speech-model status` to read availability, then
  `powerdive speech-model install whisper:small` only on request. Install emits
  `progress 0.00` through `progress 1.00` and ends with `ready` or `error ...`.
  Each download uses a pinned revision and SHA-256. Remove weights with
  `powerdive speech-model remove whisper:small` after stopping the recognizer.
  The Rust microphone path needs no Python `voice` extra. That extra serves
  standalone `powerdive run --voice`.

## Standalone process

For a loopback-only demo, run the following in the installed Python environment.

```powershell
python -m powerdive serve --host 127.0.0.1 --port 8765 --provider fake:demo --decider local --stt fake:search
```

The CLI prints `brain listening on ws://…/v1/session` after binding both
listeners and publishing the control file. Port 0 selects an ephemeral port.
Set `POWERDIVE_PORT` to the reported port for the local MCP bridge. The
loopback control socket checks a random per-run token. The session WebSocket
rejects browser origins but has no client token and cannot prove process
ownership. Keep it on a trusted local machine. The desktop uses inherited
pipes and needs neither listener.

## Storage and Codex

New Windows installs use `%LOCALAPPDATA%\Powerdive\brain`. An existing
`%USERPROFILE%\.powerdive` takes precedence for compatibility. Without
`LOCALAPPDATA`, the profile folder is the fallback. Standalone
`POWERDIVE_DATA_DIR`, `POWERDIVE_RUNS_DIR` and `POWERDIVE_MODELS_DIR` override
the application data, logs and model locations independently. The control
file stays in the default private folder so separately launched MCP clients
can locate it. Windows requires pywin32 and a local drive with verifiable
ACLs. New private directories grant the current user, Administrators and
SYSTEM access through an inheritable protected DACL. A shared writable
folder, junction or an unverifiable owner causes refusal. Use a separate
private folder for custom paths. See Microsoft's [file security and access
rights](https://learn.microsoft.com/en-us/windows/win32/fileio/file-security-and-access-rights)
and [ACE inheritance rules](https://learn.microsoft.com/en-us/windows/win32/secauthz/ace-inheritance-rules).

The optional standalone `chatgpt:` provider looks for a native Windows
`codex.exe`, including the x64 npm payload under the user's profile.
`POWERDIVE_CODEX_BIN` may specify an absolute native executable. Scripts,
relative paths, network drives and reparse points are refused. Ownership and
write permissions are checked along the path. This trust model does not
verify publisher signatures or protect against another process already
running as the same user. The app-server runs with restricted tools,
read-only sandbox, ephemeral threads and approvals disabled. The provider
must verify MCP shutdown and a ChatGPT sign-in before starting a model turn.
The desktop must explicitly opt in before offering this route.
