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
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager};
use zeroize::Zeroizing;

const MICROPHONE: &str =
    "Microphone unavailable. Check the device and allow desktop apps in Windows microphone privacy settings.";
const MODEL: &str = "Install the selected speech model and make sure this build includes the local speech runtime.";
const CANCELLED: &str = "Voice operation cancelled.";
const LIMIT: u32 = 30;

#[derive(Default, Clone)]
pub struct Control {
    cancel: Arc<AtomicBool>,
    finish: Arc<AtomicBool>,
    recording: Arc<AtomicBool>,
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
    Install { model: String },
    Remove { model: String },
    Dictate { model: String, device: String },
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
) -> Result<Vec<u8>, String> {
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
    stream.play().map_err(|_| MICROPHONE)?;
    let started = Instant::now();
    update(json!({"phase": "recording"}));
    while started.elapsed() < Duration::from_secs(LIMIT as u64) && !control.finish.load(Ordering::Acquire) {
        control.check()?;
        if lost.load(Ordering::Acquire) {
            return Err(MICROPHONE.into());
        }
        thread::sleep(Duration::from_millis(20));
    }
    drop(stream);
    control.recording.store(false, Ordering::Release);
    control.check()?;
    let mut bytes = data.lock().map_err(|_| MICROPHONE)?;
    if bytes.len() < rate as usize / 2
        || !bytes
            .as_chunks::<2>()
            .0
            .iter()
            .any(|b| i16::from_le_bytes(*b).unsigned_abs() > 128)
    {
        return Err("No clear audio. Check your microphone and try again.".into());
    }
    Ok(std::mem::take(&mut **bytes))
}

// Separate worker processes keep voice data away from planner credentials.
// Every operation goes through this closed enum and a fixed model catalog.
fn run(request: Request, control: &Control, update: impl Fn(Value)) -> Result<Value, String> {
    let mut microphone = None;
    let init = match &request {
        Request::Catalog => json!({"voice": "catalog"}),
        Request::Install { model } => json!({"voice": "install", "model": model_id(model)?}),
        Request::Remove { model } => json!({"voice": "remove", "model": model_id(model)?}),
        Request::Dictate { model, device: id } => {
            let model = model_id(model)?;
            let (device, config) = device(id)?;
            let rate = config.sample_rate();
            microphone = Some((device, config));
            json!({"voice": "dictate", "model": model, "rate": rate})
        }
    };
    let (_brain, mut pipe) = Brain::spawn(control.cancel.clone())?;
    pipe.send_text(init.to_string())?;
    let failure = match request {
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
        let Some(mut message) = read_message(&mut pipe).map_err(|_| failure)? else {
            continue;
        };
        if message.get("error").is_some() {
            return Err(failure.into());
        }
        if message.get("progress").is_some() {
            update(message);
            continue;
        }
        if message.get("ready") == Some(&Value::Bool(true)) {
            let (device, config) = microphone.take().ok_or(MICROPHONE)?;
            let pcm = record(device, config, control, &update)?;
            update(json!({"phase": "transcribing"}));
            pipe.send_binary(pcm)?;
            continue;
        }
        control.check()?;
        if matches!(request, Request::Dictate { .. }) && message["text"].as_str().is_none_or(|s| s.trim().is_empty()) {
            return Err("No speech recognized. Try again in a quieter place.".into());
        }
        if matches!(request, Request::Catalog) {
            message["devices"] = json!(devices());
        }
        return Ok(message);
    }
}

fn read_message(pipe: &mut Pipe) -> Result<Option<Value>, String> {
    match pipe.recv(Duration::from_millis(50))? {
        None => Ok(None),
        Some(Incoming::Text(s)) => serde_json::from_str(&s).map(Some).map_err(|_| MODEL.into()),
        _ => Err(MODEL.into()),
    }
}

#[tauri::command]
pub async fn speech(app: AppHandle, request: Request) -> Result<Value, String> {
    let control = Control::default();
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
    let handle = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        run(request, &control, |event| {
            let _ = handle.emit_to("main", "speech-progress", event);
        })
    })
    .await;
    app.state::<Controller>().lock().voice = None;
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
            if let Some(msg) = read_message(&mut pipe).unwrap() {
                assert!(msg["runtime"].is_boolean());
                for item in msg["models"].as_array().unwrap() {
                    assert!(model_id(item["id"].as_str().unwrap()).is_ok());
                    assert!(item["bytes"].as_u64().unwrap() > 0);
                }
                break;
            }
        }
    }
}
