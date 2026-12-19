# Powerdive

[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)
[![Platform: Windows 11 x64](https://img.shields.io/badge/Windows-11%20x64-0078D4?logo=windows)](https://github.com/YashasVM/powerdive)

**High-speed, open-source, model-agnostic voice and screen computer-use agent for Windows.**

Powerdive streams your screen and voice into a low-latency desktop execution loop: common commands execute locally in milliseconds without a model round-trip, streaming planner output runs line-by-line as it arrives, and a fast decision layer handles bounded checks while keeping you in full control.

> **Origin note:** Powerdive started as an initial clone of [Freefall](https://github.com/walidboulanouar/freefall), but has since been rewritten multiple times into its own Windows-native desktop app, Rust engine, and agent runtime. It is no longer a port or fork of Freefall—essentially every layer has been rebuilt for speed, native Windows integration, and safety.

---

## Why Powerdive is fast

Traditional computer-use agents wait for a full screenshot, a full model completion, and sequential round-trips before taking a single action. Powerdive overlaps the pipeline:

```mermaid
flowchart LR
    S[Windows Graphics Capture<br/>change-gated, timestamped] --> P
    UIA[UI Automation tree] --> P
    V[Voice / Text<br/>local streaming dictation] --> I{Instant command?<br/>~1 ms local}
    I -->|yes| G
    I -->|no| D{Fast decision layer<br/>for me? done? risky?}
    D --> P[Planner model<br/>streams 1 command/line]
    P -->|executes as each line completes| G[Safety gate<br/>rules, risk, consent]
    D --> G
    G --> E[Native Rust Executor<br/>UIA, Win32 input, GDI+ overlays]
    E --> W[Windows Desktop]
    W -->|fresh frames| S
    U[You: Esc twice,<br/>mouse or keyboard] -.->|instant stop / pause| E
```

- **Instant local commands (~1 ms):** Common actions (`scroll down`, `next tab`, `zoom in`, `press ctrl+t`, `click`, `type ...`, `open ...`, `again`) execute locally without calling any LLM.
- **Line-by-line streaming execution:** Commands (`click`, `type`, `press`, `drag`, `scroll`, ...) are dispatched the moment each line finishes streaming from the planner.
- **Change-gated WGC capture & UI Automation:** Native Rust Windows Graphics Capture (`~2.5 ms` median JPEG capture) paired with live UIA element inspection—only changed frames move through the loop.
- **Fast decision backend:** Short bounded checks (intent, completion, staleness, risk) run separately so the main planner only plans.

---

## Features

- **Native Windows desktop app (Tauri 2 + Rust):** System tray shell, single-instance management, onboarding, settings, opt-in history, routines with replay, app notes, and an unsigned WiX 5 MSI installer.
- **Four execution modes:**
  - **Dry-run** — Plans on your real screen and previews actions without clicking anything.
  - **Background** — Acts inside a chosen target window via UI Automation without stealing your cursor.
  - **Drive** — Direct mouse/keyboard control with explicit consent and instant human takeover cleanup.
  - **Guide** — Explains, points, and draws click-through GDI+ overlays (`WDA_EXCLUDEFROMCAPTURE`) without acting.
- **Any model, local or hosted:** Pick any planner with `vendor:model` — OpenAI, Anthropic, Google Gemini, OpenRouter, Ollama, LM Studio, vLLM, OpenAI-compatible servers, or your ChatGPT plan via Codex CLI. Supports OpenAI Realtime, Gemini Live, and Gemini Computer Use.
- **Local voice & spoken replies:** Streaming on-device dictation (ONNX / `transcribe-cpp` / local Whisper) with provisional/final transcripts that never auto-submit unexpectedly, plus opt-in Windows SAPI spoken replies with immediate barge-in interruption.
- **Built-in safety & privacy:**
  - Press **Esc twice** to stop everything immediately; moving the mouse or typing pauses execution and releases any held inputs.
  - Protected password fields are masked and blocked from accidental interaction.
  - Explicit confirmation before sending, deleting, paying, or high-risk actions.
  - Secrets are stored in Windows Credential Manager; local brain communication stays on loopback / private inherited pipes.
- **MCP server:** Run `powerdive mcp` to let external agents (Claude Code, Codex, Cursor, etc.) observe the screen and dispatch commands through the same safety gate.

---

## Quick start (Windows 11 x64)

### Prerequisites
- Windows 11 x64 (WebView2 Runtime for the desktop UI)
- Python 3.12+ and [uv](https://docs.astral.sh/uv/)
- Rust toolchain (`1.85+`) and Node.js (`20+`) for building the native engine & desktop app

### Setup & run from source

```powershell
git clone https://github.com/YashasVM/powerdive.git
cd powerdive

# Create .venv and install Powerdive + dev/voice/local-stt dependencies
pwsh scripts/windows.ps1 setup

# Verify environment & provider configuration
.venv\Scripts\powerdive.exe doctor
```

Run a scripted offline dry run (no API key, no clicks):

```powershell
.venv\Scripts\powerdive.exe run --provider fake:demo --decider local --text "hi"
```

Run a live or dry-run task with your own model:

```powershell
$env:OPENROUTER_API_KEY = "..."
.venv\Scripts\powerdive.exe run --dry-run --text "search for release notes in the browser" `
  --provider openrouter:anthropic/claude-haiku-5.5 --decider local
```

Add `--live` when you are ready for real execution (press **Esc twice** at any time to stop).

### Development commands

`scripts/windows.ps1` wraps the main build, test, and packaging workflows:

```powershell
pwsh scripts/windows.ps1 check          # Format, lint, and static checks
pwsh scripts/windows.ps1 test           # Python + Rust unit/headless tests
pwsh scripts/windows.ps1 desktop-build  # Build Tauri 2 desktop UI + Rust binary
pwsh scripts/windows.ps1 desktop-test   # Vitest UI + desktop Rust + bridge tests
pwsh scripts/windows.ps1 benchmark      # Run offline latency pipeline benchmark
pwsh scripts/windows.ps1 msi -IncludeDesktop -IncludeLocalSpeech  # Build WiX 5 MSI
```

---

## Architecture

```text
src/powerdive/             Python brain: planner loop, instant grammar, deciders,
                           providers, local/hosted voice, safety gate, MCP, server
clients/core/              Shared Rust protocol, session state, safety & privacy filters
clients/windows/           Native Rust Windows engine: WGC capture, UI Automation,
                           Win32 input injection, non-activating GDI+ overlays
clients/windows-desktop/   Tauri 2 desktop shell, TypeScript UI, Credential Manager,
                           private-pipe brain supervisor, SAPI speech & routines
protocol/                  Versioned client/brain WebSocket protocol schema
benchmarks/                Offline latency benchmarks and desktop task fixtures
scripts/                   PowerShell dev/build/MSI scripts and CI gates
```

---

## License

MIT — see [LICENSE](LICENSE).
