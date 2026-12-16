//! Explicit, in-memory microphone dictation to an editable draft.
//! Neither an audio device handle nor PCM ever crosses into the WebView.
use crate::{
    brain::{Brain, Pipe},
    controller::Controller,
};
use cpal::{
    Device, FromSample, Sample, SampleFormat, Stream, SupportedStreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use freefall_client_core::transport::{Incoming, Transport};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager};
use windows::Win32::UI::{
    Input::KeyboardAndMouse::{
        GetAsyncKeyState, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey, VK_CONTROL, VK_SHIFT,
        VK_SPACE,
    },
    WindowsAndMessaging::{MSG, PM_REMOVE, PeekMessageW, WM_HOTKEY},
};
use zeroize::Zeroizing;

const MICROPHONE: &str =
    "Microphone unavailable. Check the device and allow desktop apps in Windows microphone privacy settings.";
const MODEL: &str = "Install the selected speech model and make sure this build includes the local speech runtime.";
const CANCELLED: &str = "Voice operation cancelled.";
const LIMIT: u32 = 30;
const SHORTCUT_ERROR: &str =
    "Ctrl+Shift+Space is unavailable. Check other apps for a conflicting shortcut, or use Space on Start recording.";
const PREFS_ERROR: &str = "Could not read voice preferences. Save them again to reset.";

#[derive(Clone, Default, Deserialize, Serialize, PartialEq, Debug)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Preferences {
    model: String,
    device: String,
    language: String,
    hotkey: bool,
    spoken: bool,
}

impl Preferences {
    fn validate(&self) -> Result<(), String> {
        if !self.model.is_empty() {
            model_id(&self.model)?;
        }
        validate_language(&self.model, &self.language)?;
        if self.device.len() > 2048
            || self.device.chars().any(char::is_control)
            || self.hotkey && (self.device.is_empty() || self.model.is_empty())
        {
            return Err("Select a microphone and speech model before enabling push-to-talk.".into());
        }
        Ok(())
    }

    fn load(dir: &Path) -> Result<Self, String> {
        let bytes = match fs::read(dir.join("voice.json")) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(_) => return Err(PREFS_ERROR.into()),
        };
        let prefs: Self = serde_json::from_slice(&bytes).map_err(|_| PREFS_ERROR)?;
        prefs.validate()?;
        Ok(prefs)
    }

    fn save(&self, dir: &Path) -> Result<(), String> {
        self.validate()?;
        let next = dir.join("voice.json.new");
        let bytes = serde_json::to_vec(self).map_err(|_| PREFS_ERROR)?;
        fs::create_dir_all(dir)
            .and_then(|()| fs::write(&next, bytes))
            .and_then(|()| fs::rename(&next, dir.join("voice.json")))
            .map_err(|_| "Could not save voice preferences. Check your profile permissions.".into())
    }
}

// Register only after opt-in. Press IDs expire on the first key release, even
// if the renderer is blocked or loses the corresponding keyboard event.
struct Shortcut {
    active: Arc<AtomicBool>,
    held: Arc<AtomicU32>,
    consumed: u32,
}

impl Drop for Shortcut {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
        self.held.store(0, Ordering::Release);
    }
}

fn chord_down() -> bool {
    // SAFETY: reads the high bit of these three virtual keys only while held.
    [VK_CONTROL, VK_SHIFT, VK_SPACE]
        .iter()
        .all(|key| unsafe { GetAsyncKeyState(key.0.into()) < 0 })
}

impl Shortcut {
    fn register(app: AppHandle) -> Result<Self, String> {
        let active = Arc::new(AtomicBool::new(true));
        let held = Arc::new(AtomicU32::new(0));
        let shortcut = Self {
            active: active.clone(),
            held: held.clone(),
            consumed: 0,
        };
        let (tx, rx) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("freefall-push-to-talk".into())
            .spawn(move || {
                let modifiers = MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT;
                // SAFETY: this thread owns the registration and its message queue.
                if unsafe { RegisterHotKey(None, 1, modifiers, VK_SPACE.0.into()) }.is_err() {
                    return;
                }
                let _ = tx.send(());
                let mut next = 0u32;
                while active.load(Ordering::Acquire) {
                    let mut message = MSG::default();
                    // SAFETY: the MSG out-parameter is live, and the filter is limited to our hotkey.
                    if unsafe { PeekMessageW(&mut message, None, WM_HOTKEY, WM_HOTKEY, PM_REMOVE) }.as_bool()
                        && message.message == WM_HOTKEY
                        && message.wParam.0 == 1
                        && chord_down()
                    {
                        crate::speech::stop();
                        // The shortcut may interrupt playback during a task,
                        // but must not steal focus from a running Drive session.
                        let busy = {
                            let owner = app.state::<Controller>();
                            let state = owner.lock();
                            state.voice.is_some() || state.library_busy || state.snapshot().active
                        };
                        if busy || !active.load(Ordering::Acquire) {
                            continue;
                        }
                        next = next.wrapping_add(1).max(1);
                        held.store(next, Ordering::Release);
                        if let Some(window) = app.get_webview_window("main") {
                            let _ = window.show();
                            let _ = window.unminimize();
                            let _ = window.set_focus();
                            if active.load(Ordering::Acquire) && chord_down() {
                                let _ = window.emit("push-to-talk", next);
                            }
                        }
                    }
                    if held.load(Ordering::Acquire) != 0 && !chord_down() {
                        held.store(0, Ordering::Release);
                    }
                    thread::sleep(Duration::from_millis(12));
                }
                // SAFETY: registered above, on this thread.
                unsafe {
                    let _ = UnregisterHotKey(None, 1);
                }
            })
            .map_err(|_| SHORTCUT_ERROR)?;
        rx.recv_timeout(Duration::from_secs(2)).map_err(|_| SHORTCUT_ERROR)?;
        Ok(shortcut)
    }

    fn claim(&mut self, id: u32) -> Result<(Arc<AtomicU32>, u32), String> {
        if id == 0 || self.consumed == id || self.held.load(Ordering::Acquire) != id {
            return Err(CANCELLED.into());
        }
        self.consumed = id;
        Ok((self.held.clone(), id))
    }
}

struct Options {
    saved: Preferences,
    shortcut: Option<Shortcut>,
    warning: Option<String>,
}

pub fn setup(app: &AppHandle) {
    let dir = app.state::<Controller>().lock().dir.clone();
    let loaded = Preferences::load(&dir);
    let mut warning = loaded.as_ref().err().cloned();
    let mut saved = loaded.unwrap_or_default();
    let shortcut = if saved.hotkey {
        Shortcut::register(app.clone())
            .map_err(|err| {
                warning = Some(err);
                saved.hotkey = false;
            })
            .ok()
    } else {
        None
    };
    if let Err(err) = crate::speech::setup(app.clone(), saved.spoken) {
        warning = Some(err);
        saved.spoken = false;
    }
    app.manage(Mutex::new(Options {
        saved,
        shortcut,
        warning,
    }));
}

#[tauri::command]
pub fn preferences(app: AppHandle) -> Value {
    let options = app.state::<Mutex<Options>>();
    let options = options.lock().unwrap_or_else(|e| e.into_inner());
    json!({"saved": options.saved, "warning": options.warning})
}

#[tauri::command]
pub fn save_preferences(app: AppHandle, prefs: Preferences) -> Result<(), String> {
    prefs.validate()?;
    let controller = app.state::<Controller>();
    let mut state = controller.lock();
    state.idle()?;
    let options = app.state::<Mutex<Options>>();
    let mut options = options.lock().unwrap_or_else(|e| e.into_inner());
    let new = if prefs.hotkey && options.shortcut.is_none() {
        Some(Shortcut::register(app.clone())?)
    } else {
        None
    };
    prefs.save(&state.dir)?;
    if !prefs.hotkey || new.is_some() {
        options.shortcut = new;
    }
    crate::speech::enable(prefs.spoken);
    options.saved = prefs;
    options.warning = None;
    Ok(())
}

#[derive(Default, Clone)]
pub struct Control {
    cancel: Arc<AtomicBool>,
    finish: Arc<AtomicBool>,
    recording: Arc<AtomicBool>,
    press: Option<(Arc<AtomicU32>, u32)>,
    space: bool,
}

impl Control {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }
    pub fn blur(&self) {
        if self.recording.load(Ordering::Acquire) {
            self.cancel();
        }
    }
    fn released(&self) -> bool {
        self.finish.load(Ordering::Acquire)
            || self.press.as_ref().is_some_and(|(held, id)| held.load(Ordering::Acquire) != *id || !chord_down())
            // SAFETY: read only the high bit of Space during a local hold.
            || (self.space && unsafe { GetAsyncKeyState(VK_SPACE.0.into()) >= 0 })
    }
    fn check(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Acquire) {
            return Err(CANCELLED.into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "lowercase", deny_unknown_fields)]
pub enum Request {
    Catalog,
    Install {
        model: String,
    },
    Remove {
        model: String,
    },
    Dictate {
        model: String,
        device: String,
        #[serde(default)]
        language: String,
        #[serde(default)]
        press: Option<u32>,
        #[serde(default)]
        space: bool,
    },
}

fn validate_language(model: &str, language: &str) -> Result<(), String> {
    if language.is_empty() || model == "canary:180m-flash" && matches!(language, "en" | "de" | "es" | "fr") {
        Ok(())
    } else {
        Err("Choose a language supported by this model.".into())
    }
}

fn model_id(id: &str) -> Result<&str, String> {
    match id {
        "parakeet:v3" | "canary:180m-flash" | "whisper:small" | "whisper:turbo" => Ok(id),
        _ => Err("Select an available speech model.".into()),
    }
}

#[derive(Serialize)]
struct Microphone {
    id: String,
    name: String,
}

fn devices() -> Vec<Microphone> {
    let host = cpal::default_host();
    let default = host.default_input_device().and_then(|device| device.id().ok());
    let mut choices = Vec::new();
    if let Ok(devices) = host.input_devices() {
        for device in devices {
            if let (Ok(id), Ok(description)) = (device.id(), device.description()) {
                let item = Microphone {
                    id: id.to_string(),
                    name: description.name().to_string(),
                };
                if Some(&id) == default.as_ref() {
                    choices.insert(0, item);
                } else {
                    choices.push(item);
                }
            }
        }
    }
    choices
}

fn device(id: &str) -> Result<(Device, SupportedStreamConfig), String> {
    let selected = cpal::default_host()
        .input_devices()
        .map_err(|_| MICROPHONE)?
        .find(|d| d.id().is_ok_and(|i| i.to_string() == id))
        .ok_or(MICROPHONE)?;
    let config = selected.default_input_config().map_err(|_| MICROPHONE)?;
    if !(8000..=96000).contains(&config.sample_rate()) || config.channels() == 0 {
        return Err("Choose a microphone with a sample rate from 8 to 96 kHz.".into());
    }
    Ok((selected, config))
}

type Buffer = Arc<Mutex<Zeroizing<Vec<u8>>>>;

fn downmix<T: Sample>(data: &[T], channels: usize, bytes: &mut Vec<u8>, limit: usize)
where
    f32: FromSample<T>,
{
    for frame in data.chunks_exact(channels) {
        if bytes.len() + 2 > limit {
            return;
        }
        let mono = frame.iter().map(|s| s.to_sample::<f32>()).sum::<f32>() / channels as f32;
        let sample = (mono.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
}

fn stream<T: cpal::SizedSample>(
    device: Device,
    config: SupportedStreamConfig,
    data: Buffer,
    lost: Arc<AtomicBool>,
) -> Result<Stream, String>
where
    f32: FromSample<T>,
{
    let channels = config.channels() as usize;
    let limit = (config.sample_rate() * 2 * LIMIT) as usize;
    device
        .build_input_stream(
            config.into(),
            move |input: &[T], _| {
                if let Ok(mut samples) = data.try_lock() {
                    downmix(input, channels, &mut samples, limit);
                }
            },
            move |_| lost.store(true, Ordering::Release),
            None,
        )
        .map_err(|_| MICROPHONE.into())
}

fn record(
    device: Device,
    config: SupportedStreamConfig,
    control: &Control,
    update: &impl Fn(Value),
    pipe: &mut Pipe,
) -> Result<(), String> {
    control.check()?;
    let lost = Arc::new(AtomicBool::new(false));
    let rate = config.sample_rate();
    let data = Arc::new(Mutex::new(Zeroizing::new(Vec::with_capacity(
        (rate * 2 * LIMIT) as usize,
    ))));
    let stream = match config.sample_format() {
        SampleFormat::I16 => stream::<i16>,
        SampleFormat::U16 => stream::<u16>,
        SampleFormat::I32 => stream::<i32>,
        SampleFormat::F32 => stream::<f32>,
        _ => return Err("Choose a microphone that supports standard PCM audio.".into()),
    }(device, config, data.clone(), lost.clone())?;
    control.check()?;
    if control.released() {
        return Err(CANCELLED.into());
    }
    stream.play().map_err(|_| MICROPHONE)?;
    let started = Instant::now();
    update(json!({"phase": "recording"}));
    let mut sent = 0;
    while started.elapsed() < Duration::from_secs(LIMIT as u64) && !control.released() {
        control.check()?;
        if lost.load(Ordering::Acquire) {
            return Err(MICROPHONE.into());
        }
        // Copy at most once per quarter second. Never block the capture
        // callback on a pipe write, decoder or renderer.
        let chunk = {
            let bytes = data.lock().map_err(|_| MICROPHONE)?;
            (bytes.len() - sent >= rate as usize / 2).then(|| bytes[sent..].to_vec())
        };
        if let Some(chunk) = chunk {
            sent += chunk.len();
            pipe.send_binary(chunk).map_err(|_| MODEL)?;
        }
        if let Some(message) = read_message(pipe, Duration::from_millis(15))? {
            if let Some(partial) = message["partial"].as_str() {
                update(json!({"partial": partial}));
            } else {
                return Err(failure(&message, MODEL).into());
            }
        }
    }
    drop(stream);
    control.recording.store(false, Ordering::Release);
    control.check()?;
    if lost.load(Ordering::Acquire) {
        return Err(MICROPHONE.into());
    }
    let bytes = data.lock().map_err(|_| MICROPHONE)?;
    if bytes.len() > sent {
        pipe.send_binary(bytes[sent..].to_vec()).map_err(|_| MODEL)?;
    }
    update(json!({"phase": "transcribing"}));
    pipe.send_text("finish".into()).map_err(|_| MODEL.into())
}

fn failure<'a>(message: &Value, fallback: &'a str) -> &'a str {
    match message["error"].as_str() {
        Some("runtime") => {
            "Local speech is missing. Install the local-stt extra in the Python environment used by Freefall."
        }
        Some("python") => "Local speech requires a Freefall runtime with Python 3.12 or 3.13.",
        Some("missing") => "This model is missing or incomplete. Refresh and download it again.",
        Some("language") => "Choose a supported language for this model.",
        Some("network") => "Download failed. Check your connection to Hugging Face and try again.",
        Some("integrity") => "The model failed verification. The invalid file was discarded. Try the download again.",
        Some("space") => "There is not enough disk space for the model. Free up space and try again.",
        Some("storage") => "Cannot access speech model files. Check your profile permissions and try again.",
        Some("decoder") => {
            "Local transcription failed. Check the speech runtime, or remove and download the model again."
        }
        Some("silence") => "No clear audio. Check your microphone and try again.",
        Some("empty") => "No speech recognized. Try again in a quieter place.",
        Some("audio") => "Invalid microphone data. Refresh devices and try again.",
        _ => fallback,
    }
}

// Separate worker processes keep voice data away from planner credentials.
// Every operation goes through this closed enum and a fixed model catalog.
fn run(request: Request, control: &Control, update: impl Fn(Value)) -> Result<Value, String> {
    control.check()?;
    if control.released() {
        return Err(CANCELLED.into());
    }
    let mut microphone = None;
    let init = match &request {
        Request::Catalog => json!({"voice": "catalog"}),
        Request::Install { model } => json!({"voice": "install", "model": model_id(model)?}),
        Request::Remove { model } => json!({"voice": "remove", "model": model_id(model)?}),
        Request::Dictate {
            model,
            device: id,
            language,
            ..
        } => {
            let model = model_id(model)?;
            validate_language(model, language)?;
            let (device, config) = device(id)?;
            let rate = config.sample_rate();
            microphone = Some((device, config));
            json!({"voice": "dictate", "model": model, "rate": rate, "language": language})
        }
    };
    let (_brain, mut pipe) = Brain::spawn(control.cancel.clone())?;
    pipe.send_text(init.to_string())?;
    let fallback = match request {
        Request::Install { .. } => {
            "Download failed. Check your connection, free space and model folder permissions. Only files matching the pinned hashes are installed."
        }
        Request::Remove { .. } => "Could not remove that model. Check your folder permissions.",
        _ => MODEL,
    };
    let timeout = if matches!(request, Request::Install { .. }) {
        3600
    } else {
        120
    };
    let start = Instant::now();
    loop {
        control.check()?;
        if start.elapsed().as_secs() >= timeout {
            return Err("Speech operation timed out.".into());
        }
        if microphone.is_some() && control.released() {
            return Err(CANCELLED.into());
        }
        let Some(mut message) = read_message(&mut pipe, Duration::from_millis(35)).map_err(|_| fallback)? else {
            continue;
        };
        if message.get("error").is_some() {
            return Err(failure(&message, fallback).into());
        }
        if message.get("partial").is_some() {
            // A preview may have been in flight when the user released PTT.
            continue;
        }
        if message.get("progress").is_some() {
            update(message);
            continue;
        }
        if message.get("ready") == Some(&Value::Bool(true)) {
            if message["stream"] != 1 {
                return Err("The speech worker needs updating. Repair the Freefall installation.".into());
            }
            let (device, config) = microphone.take().ok_or(MICROPHONE)?;
            record(device, config, control, &update, &mut pipe)?;
            continue;
        }
        control.check()?;
        if matches!(request, Request::Dictate { .. })
            && (microphone.is_some() || message["text"].as_str().is_none_or(|s| s.trim().is_empty()))
        {
            return Err("No speech recognized. Try again in a quieter place.".into());
        }
        if matches!(request, Request::Catalog) {
            message["devices"] = json!(devices());
        }
        return Ok(message);
    }
}

fn read_message(pipe: &mut Pipe, timeout: Duration) -> Result<Option<Value>, String> {
    match pipe.recv(timeout).map_err(|_| MODEL)? {
        None => Ok(None),
        Some(Incoming::Text(s)) => serde_json::from_str(&s).map(Some).map_err(|_| MODEL.into()),
        _ => Err(MODEL.into()),
    }
}

#[tauri::command]
pub async fn speech(app: AppHandle, request: Request) -> Result<Value, String> {
    let mut control = Control::default();
    if let Request::Dictate {
        model,
        device,
        language,
        press,
        space,
    } = &request
    {
        crate::speech::stop();
        control.space = *space;
        if let Some(id) = press {
            let options = app.state::<Mutex<Options>>();
            let mut options = options.lock().unwrap_or_else(|e| e.into_inner());
            let saved = &options.saved;
            if *space
                || !saved.hotkey
                || &saved.model != model
                || &saved.device != device
                || &saved.language != language
            {
                return Err(CANCELLED.into());
            }
            control.press = Some(options.shortcut.as_mut().ok_or(CANCELLED)?.claim(*id)?);
        }
    }
    control
        .recording
        .store(matches!(request, Request::Dictate { .. }), Ordering::Release);
    {
        let host = app.state::<Controller>();
        let mut state = host.lock();
        state.idle()?;
        state.voice = Some(control.clone());
    }
    if matches!(request, Request::Dictate { .. })
        && !app
            .get_webview_window("main")
            .is_some_and(|w| w.is_focused().unwrap_or(false))
    {
        control.cancel();
    }
    // A cancel can race asynchronous command dispatch. Signal that the
    // handle is registered so a discarded UI operation can cancel again.
    let _ = app.emit_to("main", "speech-progress", json!({"phase":"starting"}));
    let handle = app.clone();
    let guard = control.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        run(request, &control, |event| {
            let _ = handle.emit_to("main", "speech-progress", event);
        })
    })
    .await;
    app.state::<Controller>().lock().voice = None;
    guard.check()?;
    result.map_err(|_| "Voice worker stopped unexpectedly.")?
}

#[tauri::command]
pub fn end_speech(app: AppHandle, discard: bool) {
    if let Some(control) = &app.state::<Controller>().lock().voice {
        if discard {
            control.cancel();
        } else {
            control.finish.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preferences_require_explicit_consent_and_valid_local_choices() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("voice-settings-{}", std::process::id()));
        let mut prefs = Preferences::load(&dir).unwrap();
        assert!(!prefs.hotkey && !prefs.spoken);
        prefs.hotkey = true;
        assert!(prefs.validate().is_err());
        prefs.model = "canary:180m-flash".into();
        prefs.device = "opaque WASAPI ID".into();
        prefs.language = "fr".into();
        prefs.save(&dir).unwrap();
        assert_eq!(Preferences::load(&dir).unwrap(), prefs);
        prefs.model = "whisper:small".into();
        assert!(prefs.validate().is_err());
        prefs.language.clear();
        prefs.model = "hosted:invalid".into();
        assert!(prefs.validate().is_err());
        fs::write(dir.join("voice.json"), b"{\"spoken\":true}").unwrap();
        assert!(Preferences::load(&dir).is_err());
        fs::remove_file(dir.join("voice.json")).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn shortcut_is_one_use_and_expires_on_release_or_disable() {
        let held = Arc::new(AtomicU32::new(7));
        let mut shortcut = Shortcut {
            active: Arc::new(AtomicBool::new(true)),
            held: held.clone(),
            consumed: 0,
        };
        assert!(shortcut.claim(0).is_err());
        assert!(shortcut.claim(6).is_err());
        let control = Control {
            press: Some(shortcut.claim(7).unwrap()),
            ..Control::default()
        };
        assert!(shortcut.claim(7).is_err());
        held.store(0, Ordering::Release);
        assert!(control.released());
        assert!(shortcut.claim(7).is_err());
        held.store(8, Ordering::Release);
        let next = Control {
            press: Some(shortcut.claim(8).unwrap()),
            ..Control::default()
        };
        drop(shortcut);
        assert!(next.released());
    }

    #[test]
    fn early_release_or_cancellation_never_reaches_a_microphone_or_worker() {
        for discard in [true, false] {
            let control = Control::default();
            if discard {
                control.cancel();
            } else {
                control.finish.store(true, Ordering::Release);
            }
            let request = Request::Dictate {
                model: "invalid".into(),
                device: String::new(),
                language: String::new(),
                press: None,
                space: false,
            };
            assert_eq!(run(request, &control, |_| panic!()).unwrap_err(), CANCELLED);
        }
    }

    #[test]
    fn unknown_worker_failures_never_escape_verbatim() {
        let message = json!({"error": "private path"});
        assert_eq!(failure(&message, MODEL), MODEL);
        for code in [
            "runtime",
            "python",
            "missing",
            "language",
            "network",
            "integrity",
            "space",
            "storage",
            "decoder",
            "silence",
            "empty",
            "audio",
        ] {
            assert_ne!(failure(&json!({"error":code}), MODEL), MODEL);
        }
    }

    #[test]
    fn converts_interleaved_pcm_with_saturation_and_a_hard_limit() {
        let mut bytes = Vec::new();
        downmix(&[1.0f32, -1.0, 1.5, 1.5, -2.0, -1.0, 1.0, 1.0], 2, &mut bytes, 6);
        assert_eq!(bytes, [0, 0, 255, 127, 1, 128]);
        let mut mono = Vec::new();
        downmix(&[0i16, 16384, -16384], 1, &mut mono, 6);
        assert_eq!(mono, [0, 0, 0, 64, 0, 192]);
    }

    #[test]
    fn rejects_paths_and_nonlocal_models_before_opening_device() {
        assert!(model_id("openai:any").is_err());
        assert!(model_id("../whisper:small").is_err());
        assert!(model_id("whisper:small").is_ok());
        assert!(
            serde_json::from_str::<Request>(r#"{"action":"dictate","model":"whisper:small","device":"a","url":"bad"}"#)
                .is_err()
        );
        let c = Control::default();
        c.recording.store(true, Ordering::Release);
        c.blur();
        assert!(c.check().is_err());
    }

    #[test]
    #[ignore = "requires the debug Python interpreter. No microphone or model download"]
    fn local_catalog_over_private_pipe() {
        let (_brain, mut pipe) = Brain::spawn(Arc::default()).unwrap();
        pipe.send_text(json!({"voice":"catalog"}).to_string()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(Instant::now() < deadline);
            if let Some(msg) = read_message(&mut pipe, Duration::from_millis(50)).unwrap() {
                assert!(msg["runtime"].is_boolean());
                for item in msg["models"].as_array().unwrap() {
                    assert!(model_id(item["id"].as_str().unwrap()).is_ok());
                    assert!(item["bytes"].as_u64().unwrap() > 0);
                    for language in item["languages"].as_array().unwrap() {
                        let prefs = Preferences {
                            model: item["id"].as_str().unwrap().into(),
                            language: language.as_str().unwrap().into(),
                            ..Preferences::default()
                        };
                        prefs.validate().unwrap();
                    }
                }
                break;
            }
        }
    }
}
