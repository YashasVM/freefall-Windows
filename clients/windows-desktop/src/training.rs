//! Opt-in voice journal with an optional durable outbox for the Drive backup task.
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

const SEGMENT_BYTES: u64 = 128 * 1024;
const MAX_ROWS: usize = 100;
const MAX_STEPS: usize = 32;

#[derive(Clone)]
pub struct Recorder(Arc<Mutex<Journal>>);

struct Journal {
    dir: PathBuf,
    enabled: bool,
    epoch: u64,
    write_error: bool,
}

#[derive(Serialize)]
pub struct History {
    enabled: bool,
    write_error: bool,
    rows: Vec<Row>,
}

#[derive(Serialize, Deserialize)]
struct Row {
    time_ms: u64,
    source: String,
    transcript: String,
    interpretation: String,
    outcome: String,
    steps: Vec<Step>,
    omitted_steps: u32,
}

#[derive(Serialize, Deserialize)]
struct Step {
    action: String,
    outcome: String,
}

pub struct Turn {
    recorder: Recorder,
    epoch: u64,
    row: Row,
}

impl Recorder {
    pub fn new(dir: PathBuf) -> Self {
        let dir = dir.join("training");
        let enabled = dir.join("enabled").is_file();
        Self(Arc::new(Mutex::new(Journal {
            dir,
            enabled,
            epoch: 0,
            write_error: false,
        })))
    }

    pub fn begin(&self, source: &'static str, transcript: &str) -> Option<Turn> {
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.enabled.then(|| Turn {
            recorder: self.clone(),
            epoch: state.epoch,
            row: Row {
                time_ms: SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64,
                source: source.into(),
                transcript: redact(transcript),
                interpretation: "undetermined".into(),
                outcome: "interrupted or unavailable".into(),
                steps: Vec::new(),
                omitted_steps: 0,
            },
        })
    }
}

impl Turn {
    pub fn transcript(&mut self, text: &str) {
        self.row.transcript = redact(text);
    }

    pub fn observe(turn: &mut Option<Self>, interpretation: &'static str, outcome: &'static str) {
        if let Some(turn) = turn {
            turn.interpretation(interpretation);
            turn.outcome(outcome);
        }
    }

    pub fn interpretation(&mut self, value: &'static str) {
        self.row.interpretation = value.into();
    }

    pub fn outcome(&mut self, value: &'static str) {
        self.row.outcome = value.into();
    }

    pub fn step(&mut self, action: &'static str, outcome: &'static str) {
        if matches!(action, "type" | "command") {
            self.row.transcript = "[redacted]".into();
        }
        if self.row.steps.len() < MAX_STEPS {
            self.row.steps.push(Step {
                action: action.into(),
                outcome: outcome.into(),
            });
        } else {
            self.row.omitted_steps = self.row.omitted_steps.saturating_add(1);
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut state = self.recorder.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.enabled && state.epoch == self.epoch && state.append(&self.row).is_err() {
            state.write_error = true;
        }
    }
}

fn remove(path: PathBuf) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

impl Journal {
    fn set_enabled(&mut self, enabled: bool) -> io::Result<()> {
        if enabled {
            fs::create_dir_all(&self.dir)?;
            File::create(self.dir.join("enabled"))?;
        } else {
            remove(self.dir.join("enabled"))?;
        }
        if enabled != self.enabled {
            self.epoch = self.epoch.wrapping_add(1);
            self.enabled = enabled;
        }
        Ok(())
    }

    fn clear(&mut self) -> io::Result<()> {
        self.epoch = self.epoch.wrapping_add(1);
        remove(self.dir.join("previous.jsonl"))?;
        remove(self.dir.join("turns.jsonl"))?;
        self.write_error = false;
        Ok(())
    }

    fn append(&self, row: &Row) -> io::Result<()> {
        let mut bytes = serde_json::to_vec(row)?;
        if self.dir.join("drive-backup").is_file() {
            let mut options = OpenOptions::new();
            options.create(true).append(true);
            // The backup task can rename a closed batch, never an active writer.
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                options.share_mode(1);
            }
            let mut pending = options.open(self.dir.join("archive_pending.jsonl"))?;
            bytes.push(b'\n');
            pending.write_all(&bytes)?;
            pending.sync_data()?;
            bytes.pop();
        }
        // A leading delimiter isolates an incomplete line left by a crash.
        bytes.insert(0, b'\n');
        let path = self.dir.join("turns.jsonl");
        let size = match path.metadata() {
            Ok(meta) => meta.len(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => 0,
            Err(e) => return Err(e),
        };
        if size + bytes.len() as u64 > SEGMENT_BYTES {
            let previous = self.dir.join("previous.jsonl");
            remove(previous.clone())?;
            if size <= SEGMENT_BYTES {
                fs::rename(&path, previous)?;
            } else {
                remove(path.clone())?;
            }
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?
            .write_all(&bytes)
    }

    fn history(&self) -> io::Result<History> {
        let mut rows = Vec::new();
        for name in ["turns.jsonl", "previous.jsonl"] {
            let file = match File::open(self.dir.join(name)) {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            let mut bytes = Vec::new();
            file.take(SEGMENT_BYTES).read_to_end(&mut bytes)?;
            rows.extend(
                bytes
                    .rsplit(|b| *b == b'\n')
                    .filter_map(|line| serde_json::from_slice(line).ok())
                    .take(MAX_ROWS - rows.len()),
            );
        }
        Ok(History {
            enabled: self.enabled,
            write_error: self.write_error,
            rows,
        })
    }
}

fn redact(text: &str) -> String {
    // Never keep payloads for password/secret entry or sending personal data.
    // Keep the scan bounded and reject overlong input before inspecting it.
    if text.len() > 4096 {
        return "[redacted]".into();
    }
    let lower = text.to_lowercase();
    if [
        "password",
        "passcode",
        "passphrase",
        "credential",
        "secret",
        "token",
        "api key",
        "private key",
        "credit card",
        "social security",
        "bank account",
        "routing number",
        "pin",
        "verification code",
        "one time code",
        "type ",
        "paste ",
        "enter ",
        "fill in ",
        "send ",
        "email ",
        "address",
        "write ",
        "dictate ",
        "text message",
        "phone number",
    ]
    .iter()
    .any(|term| lower.contains(term))
    {
        return "[redacted]".into();
    }
    text.split_whitespace()
        .map(|word| {
            if word.len() > 32
                || word.contains(['@', '/', '\\', '=', ':'])
                || word.chars().any(|c| c.is_numeric() || c.is_control())
            {
                "[redacted]"
            } else {
                word
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(300)
        .collect()
}

#[tauri::command]
pub fn training_history(recorder: tauri::State<'_, Recorder>) -> Result<History, String> {
    recorder
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .history()
        .map_err(|_| "Could not read training history.".into())
}

#[tauri::command]
pub fn training_enable(recorder: tauri::State<'_, Recorder>, enabled: bool) -> Result<(), String> {
    recorder
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set_enabled(enabled)
        .map_err(|_| "Could not change training recording.".into())
}

#[tauri::command]
pub fn training_clear(recorder: tauri::State<'_, Recorder>) -> Result<(), String> {
    recorder
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear()
        .map_err(|_| "Could not clear training history.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consent_persists_and_clear_or_disable_invalidates_in_flight_turns() {
        let dir = tempfile::tempdir().unwrap();
        let recorder = Recorder::new(dir.path().to_owned());
        assert!(recorder.begin("hands-free", "open Calculator").is_none());
        assert!(!dir.path().join("training").exists());
        recorder.0.lock().unwrap().set_enabled(true).unwrap();
        assert!(Recorder::new(dir.path().to_owned()).0.lock().unwrap().enabled);
        let before_clear = recorder.begin("hands-free", "open Calculator").unwrap();
        recorder.0.lock().unwrap().clear().unwrap();
        let before_disable = recorder.begin("hands-free", "scroll down").unwrap();
        {
            let mut state = recorder.0.lock().unwrap();
            state.set_enabled(false).unwrap();
            assert!(!Recorder::new(dir.path().to_owned()).0.lock().unwrap().enabled);
            state.set_enabled(true).unwrap();
        }
        drop((before_clear, before_disable));
        assert!(recorder.0.lock().unwrap().history().unwrap().rows.is_empty());
    }

    #[test]
    fn redacts_payloads_and_bounds_transcripts() {
        assert_eq!(redact("Open Calculator"), "Open Calculator");
        assert_eq!(redact("My password is unlike-anything"), "[redacted]");
        assert_eq!(redact("type confidential words"), "[redacted]");
        assert_eq!(
            redact("Search alex@example.org or 123-45-6789"),
            "Search [redacted] or [redacted]"
        );
        assert_eq!(redact("é".repeat(3000).as_str()), "[redacted]");
        assert_eq!(redact(&"word ".repeat(100)).chars().count(), 300);
    }

    #[test]
    fn rows_keep_turns_separate_and_rotate_with_a_fixed_byte_limit() {
        let dir = tempfile::tempdir().unwrap();
        let recorder = Recorder::new(dir.path().to_owned());
        recorder.0.lock().unwrap().set_enabled(true).unwrap();
        File::create(dir.path().join("training/drive-backup")).unwrap();
        let mut first = recorder.begin("hands-free", "Scroll down").unwrap();
        let mut second = recorder.begin("hands-free", "Open Calculator").unwrap();
        first.interpretation("navigate");
        first.step("scroll", "executor reported failure");
        second.interpretation("open app");
        second.outcome("launch requested");
        drop(second);
        drop(first);
        let history = recorder.0.lock().unwrap().history().unwrap();
        assert_eq!(history.rows[0].transcript, "Scroll down");
        assert_eq!(history.rows[0].steps[0].outcome, "executor reported failure");
        assert!(history.rows[1].steps.is_empty());
        for _ in 0..120 {
            let mut turn = recorder.begin("hands-free", "Scroll down").unwrap();
            for _ in 0..40 {
                turn.step("scroll", "executor reported ok");
            }
        }
        let state = recorder.0.lock().unwrap();
        let archive = fs::read_to_string(state.dir.join("archive_pending.jsonl")).unwrap();
        assert_eq!(archive.lines().count(), 122);
        assert!(archive.lines().all(|line| serde_json::from_str::<Row>(line).is_ok()));
        for name in ["turns.jsonl", "previous.jsonl"] {
            assert!(state.dir.join(name).metadata().unwrap().len() <= SEGMENT_BYTES);
        }
        let rows = state.history().unwrap().rows;
        assert_eq!(rows.len(), MAX_ROWS);
        assert_eq!(rows[0].steps.len(), MAX_STEPS);
        assert_eq!(rows[0].omitted_steps, 8);
    }

    #[test]
    fn incomplete_tail_does_not_hide_other_turns() {
        let dir = tempfile::tempdir().unwrap();
        let recorder = Recorder::new(dir.path().to_owned());
        recorder.0.lock().unwrap().set_enabled(true).unwrap();
        drop(recorder.begin("dictation", "Hello"));
        let path = dir.path().join("training").join("turns.jsonl");
        OpenOptions::new()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(b"\n{broken")
            .unwrap();
        drop(recorder.begin("dictation", "Goodbye"));
        let history = recorder.0.lock().unwrap().history().unwrap();
        assert_eq!(
            history
                .rows
                .iter()
                .map(|row| row.transcript.as_str())
                .collect::<Vec<_>>(),
            ["Goodbye", "Hello"]
        );
    }
}
