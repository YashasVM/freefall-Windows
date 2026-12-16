# Windows voice

## Using voice

Open **Voice** from the microphone button. Choose a microphone and an installed
model. Click **Start recording**, then **Transcribe**, or hold Space with
**Start recording** focused. Wait for the recording indicator before speaking.
Release the key to finish. Releasing it during startup cancels the recording.

Freefall shows a provisional transcript when local decoding keeps up. Only the
final text goes into the request editor. Dictation never submits the request,
approves an action, shares a window or starts a planner. Review the draft before
starting any task. After approval the selected planner can receive the draft.

**Save voice preferences** remembers the microphone, model, dictation language
and two independent options. Both options start off.

- **Read replies aloud with Windows** uses the system SAPI voice and default
  playback device. People nearby may hear sensitive information. **Stop
  speaking** interrupts current and queued speech without stopping the task.
  Future replies can still be spoken.
- **Hold Ctrl+Shift+Space from any app** brings Freefall forward when idle and
  uses the saved microphone while the keys are held. The shortcut also
  interrupts spoken replies. During a task it only interrupts playback.
  No microphone runs in the background. If Windows cannot register the
  shortcut, resolve the conflict or use Space on **Start recording**.

The recording limit is 30 seconds. Losing window focus during setup or recording
discards the audio. Cancel, tray Stop and window close also discard transcription
in progress. An unavailable saved microphone requires reconnection and refresh
or an explicit new selection. Freefall never substitutes another input.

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
Freefall never installs Python packages automatically. Missing dependencies,
failed verification, network errors, insufficient space, file access errors,
decoder failures and silence have distinct messages. A forced worker exit may
leave a temporary download in the model directory. It cannot count as an
installed file. Removing a model deletes its directory, including unfinished
files, and can affect other Freefall clients using it.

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
- The isolated child runs `freefall.audio.windows_worker` before the bridge
  imports the planner. It receives no planner credentials. A dictate request
  names a catalog model, its language hint and an 8–96 kHz integer sample
  rate. The worker signals `{"ready":true,"stream":1}` before capture begins.
  Binary frames carry about 250 ms of PCM each. A text frame containing
  `finish` requests final recognition. EOF, malformed audio and excess data
  never finalize an utterance.
- The worker uses the local recognizer for snapshots after two seconds and at
  most once per additional three seconds. Only one provisional decode can be
  in flight. The final decode uses the full recording. No rolling text is
  appended to the draft. The child exits after this operation.
- Only controller `Say` events feed the asynchronous SAPI worker. It treats
  text as plain UTF-16, limits each reply to 8,000 characters and keeps at
  most eight pending replies, dropping the oldest on overflow. Stop wakes
  the worker, invalidates queued replies and requests a SAPI purge. Starting
  dictation, starting a new task, clearing the task, disabling speech and
  stopping or failing a task also interrupt playback.

## Limits and validation

This is local dictation and playback. The Windows engine does not negotiate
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
