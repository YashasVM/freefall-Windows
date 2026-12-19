# Windows voice

## OpenAI dictation

Select the microphone, choose **OpenAI dictation · Codex**, and save voice preferences. Choose a signed-in ChatGPT profile under Settings. Dictation uses that profile independently of the planner model. Keep a local speech model selected if you want microphone audio to stay on this PC.

While listening, Powerdive detects pauses locally. After each utterance or push-to-talk release, the worker sends a WAV clip directly to OpenAI using the ChatGPT dictation endpoint. It waits for a final transcript before acting. The webview receives no Codex tokens. The endpoint is an internal Codex service and availability and limits can change. An authentication or service error stops the request. There is no automatic switch to a paid API.

## Hands-free desktop

Choose **Start listening** in Powerdive or **Hands-free desktop** in its tray menu.
Review the first session and choose whether to remember it on this PC.
Remembered sessions start with one click, including after restarting Powerdive.
Changing provider or model resets the choice. Use **Settings → Forget hands-free
permissions** to review the options again. With the demo provider, only local commands run and no screenshots are sent. **Listen and control desktop** hides the window. Speak a
request, then pause for roughly half a second. The speech worker stays loaded
and the microphone continues capturing during replies and tasks. A new
recognized request interrupts the previous task. Say **stop** to interrupt
or **stop listening** to end the session. If you take over with the mouse,
say **continue** to have the planner reassess the interrupted task from the current desktop. The tray stop item also ends it.
If push-to-talk is enabled, Ctrl+Shift+Space ends a hands-free session.

The animated status bubble stays below the camera at the top center of the
primary display. Balanced and Fast clicks position the pointer immediately.
Deliberate animates movement. Taking over interrupts the action. Window state changes go straight to the
Windows window manager. Powerdive leaves save prompts for you.

Press **Ctrl+Alt+Space** to show or hide Powerdive. Change this shortcut in
Settings. Press **Ctrl+D** in Powerdive to toggle hands-free mode. Say
**switch to typing** to end listening and return to the command bar.

There is no wake word or speaker identification. Nearby voices can issue
commands. Use headphones to limit echo. App shortcuts stay local. Other
requests use the selected planner with screenshots of the chosen desktop and
visible foreground control labels. A fresh screenshot may be used for a
read-only result check. Flagged actions normally open a confirmation.
**Run unattended** stops the task when an action needs approval. Nearby
voices can still trigger local commands. Windows security prompts remain
under user control.

“Open T3 Code” launches the local Programs installation directly, with Nightly
as a fallback. Simple unmatched app names produce a local error. The bubble
wraps replies at a fixed width and grows vertically. Long replies cycle through
pages every 14 seconds.

## Window and page commands

Use one request at a time in hands-free mode, push-to-talk or Quick Commands.
While typing, Powerdive hides itself for commands that target the foreground app.
Use the tray to open it again.

- **Open OBS**, **open OBS Studio**, **open Recycle Bin**, **open my computer**,
  **open the Downloads folder** and **switch to OBS** work without a planner.
- **Open a new tab**, **next tab**, **previous tab**, **switch to tab 3** and
  **reopen last closed tab** work in recognized browsers.
- **Select all**, **copy**, **paste**, **save**, **undo**, **redo** and **find**
  use foreground shortcuts. **Type Hello, World!** inserts text without Enter.
- **Show me where to change the settings** requests visual guidance in the
  active app on the primary display. **Clear drawings** removes active marks.
  **Do it for me** asks the planner to act using the previous exchange.
- **Minimize this window**, **maximize Chrome** and **restore Paint** send native
  window commands. **Restore it** remembers the window Powerdive just minimized
  for two minutes. **Close** uses a separate normal close request.
- **Scroll down**, **scroll up a little**, **page down**, **go to the top**,
  **go back**, **go forward** and **refresh page** act on the foreground app.
  Scrolling uses the pane under the mouse when possible.
- **List links**, **click the second link**, **open result 3**, **click the
  Tetris link** and **click the Play button** use Windows accessibility data.
  Numbering starts at one. On recognized search pages, numbered links use
  linked result headings. If more than one label matches, specify a longer name.
- **What’s on screen?** gives the local window title, links and buttons. With
  a vision model, hands-free mode uses a fresh screenshot for scene questions
  and can interpret **click it** using the last answer. If Windows exposes no
  matching control, hands-free vision can look for it on the selected desktop.
  A control that moved or may already have received a click is never retried
  automatically by the local handler.

## Local speech performance

On Windows, **Parakeet Unified · English (T3 Code)** uses transcribe.cpp with
the English Q8_0 weights. Installation checks the installed T3 Code cache
first and copies the file only after verifying the pinned SHA-256. Removing
Powerdive's copy leaves T3 Code unchanged. The recognizer prefers a discrete
GPU with available memory for short commands and uses CPU inference for longer
speech. With saved voice preferences, Powerdive preloads the decoder at startup
and reuses it after a clean session stop. The first load can take several seconds. Powerdive uses its own speech
endpoint detection and does not import T3 Code's private settings or vocabulary.

Hands-free mode can prepare the next Codex connection while idle. That worker
receives no request or screenshot until a task starts. Each task still has a
separate worker. Recent-request and memory sharing disable this optimization.

## Using voice

Open **Voice** from the microphone button. Choose a microphone and a speech recognizer. Click **Start recording**, then **Transcribe**, or hold Space with
**Start recording** focused. Wait for the recording indicator before speaking.
Release the key to finish. Releasing it during startup cancels the recording.

In **Quick Commands**, leave the request field empty and say “Open Zen browser”
or “Close T3 Code”. Powerdive runs a matching local app command when dictation
finishes. Partial transcripts never trigger actions. Other speech becomes an
editable draft. Selecting a window also switches speech to draft mode. Sharing
a window with a planner still requires review.

**Save voice preferences** remembers the microphone, model, dictation language
and two independent options. Both options start off.

- **Read replies aloud with Windows** uses the system SAPI voice and default
  playback device. People nearby may hear sensitive information. **Stop
  speaking** interrupts current and queued speech without stopping the task.
  Future replies can still be spoken.
- **Hold Ctrl+Shift+Space from any app** brings Powerdive forward when idle and
  uses the saved microphone while the keys are held. The shortcut also
  interrupts spoken replies. During a task it only interrupts playback.
  No microphone runs in the background. If Windows cannot register the
  shortcut, resolve the conflict or use Space on **Start recording**.

The push-to-talk recording limit is 120 seconds. Losing window focus during setup or recording
discards the audio. Cancel, tray Stop and window close also discard transcription
in progress. An unavailable saved microphone requires reconnection and refresh
or an explicit new selection. Powerdive never substitutes another input.

## Runtime and downloads

Local recognition needs Python 3.12 or 3.13 with the pinned `local-stt` extra in
the managed interpreter. A source installation can use
`python -m pip install '.[local-stt]'` in the project environment.
Spoken replies use Windows speech and do not require the recognition runtime.

The catalog lists Parakeet v3, Canary 180M Flash, Whisper Small and Whisper
Turbo. Canary accepts English, German, Spanish or French. An empty selection
uses the Windows UI language where supported, then the model default. The
other models use automatic language detection. The selected dictation language
does not change the Windows playback voice.

Only **Download** fetches model weights. It uses the pinned Hugging Face
revision, checks each file against its SHA-256 digest and replaces that file
only after verification. Catalog discovery checks installed sizes.
Powerdive never installs Python packages automatically. Missing dependencies,
failed verification, network errors, insufficient space, file access errors,
decoder failures and silence have distinct messages. A forced worker exit may
leave a temporary download in the model directory. It cannot count as an
installed file. Removing a model deletes its directory, including unfinished
files, and can affect other Powerdive clients using it.

## Desktop boundary

- The Tauri commands `preferences` and `save_preferences` read and update
  `voice.json` in the app's local data directory. Its fields are `model`,
  `device`, `language`, `hotkey` and `spoken`. They contain no audio, transcript
  or credentials. Invalid settings fall back to disabled options.
- The native shortcut uses Windows `RegisterHotKey` with repeat suppressed.
  A press ID can be claimed once, while the chord remains down, for the
  saved choices only. Native key checks also stop capture if WebView key-up
  delivery is delayed. A focused main window and an idle controller are
  required for capture. Starting a voice operation invalidates pending review.
- `speech` accepts only catalog, install, remove and dictate. Rust owns the
  WASAPI stream and converts interleaved input to mono signed little-endian
  PCM16. Audio goes through the managed child's private pipe. The WebView
  receives status, provisional text and final text. `end_speech` either
  finishes recording or cancels the worker.
- The isolated child runs `powerdive.audio.windows_worker` for local models or
  `powerdive.audio.codex_dictation` for OpenAI dictation. A dictate request
  names a catalog model, its language hint and an 8–96 kHz integer sample
  rate. The worker signals `{"ready":true,"stream":1}` before capture begins.
  Binary frames carry about 250 ms of PCM each. A text frame containing
  `finish` requests final recognition. EOF, malformed audio and excess data
  never finalize an utterance.
- The local worker uses the recognizer for snapshots after two seconds and at
  most once per additional three seconds. Only one provisional decode can be
  in flight. The final decode uses the full recording. No rolling text is
  appended to the draft. The desktop keeps one decoder warm between successful utterances.
  Cancellation or a decoder failure discards that worker.
- Only controller `Say` events feed the asynchronous SAPI worker. It treats
  text as plain UTF-16, limits each reply to 8,000 characters and keeps at
  most eight pending replies, dropping the oldest on overflow. Stop wakes
  the worker, invalidates queued replies and requests a SAPI purge. Starting
  dictation, starting a new task, clearing the task, disabling speech and
  stopping or failing a task also interrupt playback.

## Limits and validation

Voice output uses local Windows playback. The Windows engine does not negotiate
`live` or `voice.out` and drops incoming binary agent audio. Live would need
separate consent for outgoing microphone and display data, a negotiated
bidirectional media path, playback interruption and reconnect handling.
The private dictation pipe is never attached to a hosted session.

Headless tests cover synthetic PCM, private framing, provisional and final
decoding with a fake recognizer, error handling, settings, shortcut expiry,
cancellation with a fake speaker, and the editable draft boundary. Interactive
validation still needs a dedicated Windows desktop for microphone permission,
unplug and reconnect, real model accuracy and timing, shortcut conflicts,
focus changes, actual speaker output and interruption latency.
