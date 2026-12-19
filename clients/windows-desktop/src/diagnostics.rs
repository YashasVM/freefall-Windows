use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, OnceLock},
    time::{SystemTime, UNIX_EPOCH},
};

const MAX_VOICE_FILES: usize = 60;
const MAX_EVENTS_BYTES: u64 = 5 * 1024 * 1024;
const MAX_SUMMARY_EVENTS: usize = 100;

fn voice_logging() -> bool {
    std::env::var_os("POWERDIVE_VOICE_DIAGNOSTICS").is_some_and(|value| value == "1")
}

static ROOT: OnceLock<PathBuf> = OnceLock::new();
static IO_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceClip {
    pub file: String,
    pub path: String,
    pub source: String,
    pub rate: u32,
    pub duration_ms: u64,
    pub rms: u32,
    pub peak: i16,
    pub muted: bool,
    pub bytes: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticEvent {
    pub ts_ms: u64,
    pub ts: String,
    pub kind: String,
    pub level: String,
    pub fields: Value,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsSummary {
    pub dir: String,
    pub voice_dir: String,
    pub runs_dir: String,
    pub voice_count: usize,
    pub failure_count: usize,
    pub run_logs: Vec<String>,
    pub events: Vec<DiagnosticEvent>,
}

pub fn init(app_data_dir: PathBuf) {
    let dir = app_data_dir.join("diagnostics");
    let _ = fs::create_dir_all(dir.join("voice"));
    let _ = ROOT.set(dir);
}

fn dir() -> PathBuf {
    if let Some(root) = ROOT.get() {
        return root.clone();
    }
    let fallback = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Powerdive")
        .join("diagnostics");
    let _ = fs::create_dir_all(fallback.join("voice"));
    fallback
}

fn runs_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("Powerdive")
        .join("brain")
        .join("runs")
}

fn lock() -> &'static Mutex<()> {
    IO_LOCK.get_or_init(|| Mutex::new(()))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn format_utc(ms: u64) -> String {
    let secs = (ms / 1000) as i64;
    let millis = ms % 1000;
    // Civil-from-days (Howard Hinnant algorithm) for zero-dependency UTC ISO timestamps.
    let z = secs.div_euclid(86_400) + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    let tod = secs.rem_euclid(86_400);
    let hh = tod / 3600;
    let mm = (tod % 3600) / 60;
    let ss = tod % 60;
    format!("{y:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}.{millis:03}Z")
}

fn file_stamp(ms: u64) -> String {
    format_utc(ms)
        .replace(['-', ':'], "")
        .replace('T', "-")
        .replace(['.', 'Z'], "")
}

fn pcm_stats(rate: u32, pcm: &[u8]) -> (u64, u32, i16, bool) {
    let sample_count = pcm.len() / 2;
    if sample_count == 0 || rate == 0 {
        return (0, 0, 0, true);
    }
    let mut sum_sq: f64 = 0.0;
    let mut peak: i32 = 0;
    for &chunk in pcm.as_chunks::<2>().0 {
        let s = i16::from_le_bytes(chunk) as i32;
        let abs = s.abs();
        if abs > peak {
            peak = abs;
        }
        sum_sq += (s as f64) * (s as f64);
    }
    let rms = (sum_sq / sample_count as f64).sqrt().round() as u32;
    let duration_ms = ((sample_count as u64) * 1000) / u64::from(rate);
    (duration_ms, rms, peak.min(i16::MAX as i32) as i16, peak == 0)
}

fn write_wav(path: &Path, rate: u32, pcm: &[u8]) -> std::io::Result<()> {
    let data_len = (pcm.len() & !1) as u32;
    let byte_rate = rate.saturating_mul(2);
    let mut header = [0u8; 44];
    header[0..4].copy_from_slice(b"RIFF");
    header[4..8].copy_from_slice(&(36u32.saturating_add(data_len)).to_le_bytes());
    header[8..12].copy_from_slice(b"WAVE");
    header[12..16].copy_from_slice(b"fmt ");
    header[16..20].copy_from_slice(&16u32.to_le_bytes());
    header[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    header[22..24].copy_from_slice(&1u16.to_le_bytes()); // mono
    header[24..28].copy_from_slice(&rate.to_le_bytes());
    header[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    header[32..34].copy_from_slice(&2u16.to_le_bytes()); // block align
    header[34..36].copy_from_slice(&16u16.to_le_bytes()); // bits per sample
    header[36..40].copy_from_slice(b"data");
    header[40..44].copy_from_slice(&data_len.to_le_bytes());

    let mut fh = fs::File::create(path)?;
    fh.write_all(&header)?;
    fh.write_all(&pcm[..data_len as usize])?;
    fh.flush()
}

fn prune_voice_dir(voice_dir: &Path) {
    let Ok(entries) = fs::read_dir(voice_dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav")))
        .collect();
    if files.len() <= MAX_VOICE_FILES {
        return;
    }
    files.sort();
    let remove = files.len() - MAX_VOICE_FILES;
    for path in files.into_iter().take(remove) {
        let _ = fs::remove_file(path);
    }
}

pub fn save_voice_wav(source: &str, rate: u32, pcm: &[u8]) -> Option<VoiceClip> {
    if !voice_logging() || pcm.len() < 2 || rate == 0 {
        return None;
    }
    let _guard = lock().lock().unwrap_or_else(|e| e.into_inner());
    let voice_dir = dir().join("voice");
    fs::create_dir_all(&voice_dir).ok()?;
    let ms = now_ms();
    let safe_source: String = source
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let file = format!("{}-{}.wav", file_stamp(ms), safe_source);
    let path = voice_dir.join(&file);
    write_wav(&path, rate, pcm).ok()?;
    prune_voice_dir(&voice_dir);
    let (duration_ms, rms, peak, muted) = pcm_stats(rate, pcm);
    Some(VoiceClip {
        file,
        path: path.display().to_string(),
        source: safe_source,
        rate,
        duration_ms,
        rms,
        peak,
        muted,
        bytes: pcm.len() & !1,
    })
}

pub fn record(kind: &str, level: &str, fields: Value) {
    if kind == "voice.utterance" && !voice_logging() { return; }
    let _guard = lock().lock().unwrap_or_else(|e| e.into_inner());
    let root = dir();
    if fs::create_dir_all(&root).is_err() {
        return;
    }
    let log_path = root.join("events.jsonl");
    if let Ok(meta) = fs::metadata(&log_path)
        && meta.len() >= MAX_EVENTS_BYTES
    {
        let _ = fs::rename(&log_path, root.join("events.prev.jsonl"));
    }
    let ms = now_ms();
    let event = DiagnosticEvent {
        ts_ms: ms,
        ts: format_utc(ms),
        kind: kind.to_owned(),
        level: level.to_owned(),
        fields,
    };
    let Ok(line) = serde_json::to_string(&event) else {
        return;
    };
    if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(&log_path) {
        let _ = writeln!(fh, "{line}");
    }
}

fn read_events(root: &Path) -> Vec<DiagnosticEvent> {
    let log_path = root.join("events.jsonl");
    let Ok(raw) = fs::read_to_string(log_path) else {
        return Vec::new();
    };
    let mut events: Vec<DiagnosticEvent> = raw
        .lines()
        .filter_map(|line| serde_json::from_str::<DiagnosticEvent>(line).ok())
        .collect();
    events.reverse();
    events.truncate(MAX_SUMMARY_EVENTS);
    events
}

fn list_recent_files(dir: &Path, ext: &str, limit: usize) -> Vec<String> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext)))
        .collect();
    files.sort();
    files.reverse();
    files
        .into_iter()
        .take(limit)
        .map(|p| p.display().to_string())
        .collect()
}

pub fn build_summary() -> DiagnosticsSummary {
    let _guard = lock().lock().unwrap_or_else(|e| e.into_inner());
    let root = dir();
    let voice_dir = root.join("voice");
    let runs = runs_dir();
    let events = read_events(&root);
    let voice_count = list_recent_files(&voice_dir, "wav", MAX_VOICE_FILES).len();
    let failure_count = events.iter().filter(|e| e.level == "error" || e.level == "warn").count();
    let run_logs = list_recent_files(&runs, "jsonl", 15);
    DiagnosticsSummary {
        dir: root.display().to_string(),
        voice_dir: voice_dir.display().to_string(),
        runs_dir: runs.display().to_string(),
        voice_count,
        failure_count,
        run_logs,
        events,
    }
}

pub fn export_report_file() -> Result<String, String> {
    let summary = build_summary();
    let _guard = lock().lock().unwrap_or_else(|e| e.into_inner());
    let root = dir();
    fs::create_dir_all(&root).map_err(|e| format!("Cannot create diagnostics folder: {e}"))?;
    let report_path = root.join("LATEST_REPORT.md");
    let mut out = String::new();
    out.push_str("# Powerdive Diagnostics Report\n\n");
    out.push_str(&format!("- **Diagnostics folder:** `{}`\n", summary.dir));
    out.push_str(&format!("- **Voice WAV clips:** `{}` ({} saved)\n", summary.voice_dir, summary.voice_count));
    out.push_str(&format!("- **Brain turn-by-turn logs:** `{}` ({} recent)\n", summary.runs_dir, summary.run_logs.len()));
    out.push_str(&format!("- **Recent warnings/failures:** {}\n\n", summary.failure_count));

    out.push_str("## Recent Failures & Warnings\n\n");
    let failures: Vec<&DiagnosticEvent> = summary
        .events
        .iter()
        .filter(|e| e.level == "error" || e.level == "warn")
        .take(30)
        .collect();
    if failures.is_empty() {
        out.push_str("_No failures or warnings recorded yet._\n\n");
    } else {
        for ev in failures {
            out.push_str(&format!(
                "- `{}` **[{}]** `{}` — `{}`\n",
                ev.ts, ev.level, ev.kind, ev.fields
            ));
        }
        out.push('\n');
    }

    out.push_str("## Recent Voice Utterances & WAV Files\n\n");
    let voices: Vec<&DiagnosticEvent> = summary
        .events
        .iter()
        .filter(|e| e.kind == "voice.utterance")
        .take(30)
        .collect();
    if voices.is_empty() {
        out.push_str("_No voice utterances recorded yet._\n\n");
    } else {
        for ev in voices {
            let f = &ev.fields;
            out.push_str(&format!(
                "- `{}` [{}] outcome=`{}` raw=`{}` normalized=`{}` wav=`{}` ({}ms, rms={}, muted={}) error=`{}`\n",
                ev.ts,
                f["source"].as_str().unwrap_or("?"),
                f["outcome"].as_str().unwrap_or("?"),
                f["rawText"].as_str().unwrap_or(""),
                f["normalizedText"].as_str().unwrap_or(""),
                f["wavPath"].as_str().unwrap_or(""),
                f["durationMs"].as_u64().unwrap_or(0),
                f["rms"].as_u64().unwrap_or(0),
                f["muted"].as_bool().unwrap_or(false),
                f["error"].as_str().unwrap_or(""),
            ));
        }
        out.push('\n');
    }

    out.push_str("## Recent Python Brain Run Logs\n\n");
    if summary.run_logs.is_empty() {
        out.push_str("_No brain run logs found yet._\n");
    } else {
        for path in &summary.run_logs {
            out.push_str(&format!("- `{path}`\n"));
        }
    }

    fs::write(&report_path, out).map_err(|e| format!("Cannot write report: {e}"))?;
    Ok(report_path.display().to_string())
}

#[tauri::command]
pub fn diagnostics_summary() -> DiagnosticsSummary {
    build_summary()
}

#[tauri::command]
pub fn diagnostics_export_report() -> Result<String, String> {
    export_report_file()
}

#[tauri::command]
pub fn diagnostics_open_folder() -> Result<(), String> {
    let root = dir();
    fs::create_dir_all(root.join("voice")).map_err(|e| format!("Cannot open diagnostics folder: {e}"))?;
    Command::new("explorer.exe")
        .arg(&root)
        .spawn()
        .map_err(|e| format!("Cannot launch Explorer: {e}"))?;
    Ok(())
}

#[tauri::command]
pub fn diagnostics_clear() -> Result<DiagnosticsSummary, String> {
    {
        let _guard = lock().lock().unwrap_or_else(|e| e.into_inner());
        let root = dir();
        for name in ["events.jsonl", "events.prev.jsonl", "LATEST_REPORT.md"] {
            let p = root.join(name);
            if p.exists() {
                let _ = fs::remove_file(p);
            }
        }
        let voice_dir = root.join("voice");
        if let Ok(entries) = fs::read_dir(&voice_dir) {
            for entry in entries.flatten() {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    record("diagnostics.cleared", "info", json!({}));
    Ok(build_summary())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_and_stats_are_valid() {
        let dir = std::env::temp_dir().join(format!("powerdive-diag-test-{}", now_ms()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("clip.wav");
        let pcm: Vec<u8> = [0i16, 1000, -1000, 2000]
            .into_iter()
            .flat_map(i16::to_le_bytes)
            .collect();
        write_wav(&path, 16_000, &pcm).unwrap();
        let bytes = fs::read(&path).unwrap();
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(bytes.len(), 44 + pcm.len());
        let (dur, rms, peak, muted) = pcm_stats(16_000, &pcm);
        assert_eq!(dur, 0);
        assert!(rms > 1000);
        assert_eq!(peak, 2000);
        assert!(!muted);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn muted_pcm_is_detected() {
        let pcm = vec![0u8; 3200];
        let (dur, rms, peak, muted) = pcm_stats(16_000, &pcm);
        assert_eq!(dur, 100);
        assert_eq!(rms, 0);
        assert_eq!(peak, 0);
        assert!(muted);
    }
}
