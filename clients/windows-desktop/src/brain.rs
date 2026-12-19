use crate::{credentials, library::Routine, settings::Settings};
use powerdive_client_core::transport::{Incoming, Transport};
use serde::Serialize;
use std::{
    collections::VecDeque,
    env,
    io::{Read, Write},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::System::{
    JobObjects::*,
    Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED},
};
use zeroize::Zeroizing;

const MAX_PACKET: usize = 8 << 20;
const START_ERROR: &str = "The local brain could not start. Check the Python installation and Powerdive dependencies.";
const LOST: &str = "Lost the local brain connection. Try the request again.";
const NO_PYTHON: &str =
    "Powerdive’s Python runtime is missing. Repair the installation or set POWERDIVE_DESKTOP_PYTHON in a debug build.";

fn interpreter() -> Result<PathBuf, String> {
    #[cfg(debug_assertions)]
    if let Some(path) = env::var_os("POWERDIVE_DESKTOP_PYTHON") {
        let path = PathBuf::from(path);
        return checked_interpreter(path);
    }
    let exe = env::current_exe().map_err(|_| NO_PYTHON)?;
    checked_interpreter(exe.with_file_name("brain").join("python/python.exe"))
}

fn checked_interpreter(path: PathBuf) -> Result<PathBuf, String> {
    if path.is_absolute()
        && path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("python.exe"))
        && path.is_file()
    {
        Ok(path)
    } else {
        Err(NO_PYTHON.into())
    }
}

// No named kernel objects, inherited job handles or requests from other clients.
fn job() -> Result<OwnedHandle, String> {
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: both null pointers request defaults. OwnedHandle adopts the
    // non-null handle. The info buffer is live and its exact size is passed.
    unsafe {
        let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if handle.is_null() {
            return Err("Windows could not create a supervised process.".into());
        }
        let job = OwnedHandle::from_raw_handle(handle);
        if SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        ) == 0
        {
            return Err("Windows could not configure process supervision.".into());
        }
        Ok(job)
    }
}

// std::process closes the primary thread handle after CreateProcess.
// The suspended child has exactly one thread before it executes any code.
fn resume_child(pid: u32) -> Result<(), String> {
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        System::{
            Diagnostics::ToolHelp::*,
            Threading::{OpenThread, ResumeThread, THREAD_SUSPEND_RESUME},
        },
    };
    // SAFETY: the process is owned and suspended, handles are checked before
    // adoption, and the initialized entry lives throughout enumeration.
    unsafe {
        let raw = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if raw == INVALID_HANDLE_VALUE {
            return Err(START_ERROR.into());
        }
        let snapshot = OwnedHandle::from_raw_handle(raw);
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut found = Thread32First(snapshot.as_raw_handle(), &mut entry);
        while found != 0 {
            if entry.th32OwnerProcessID == pid {
                let raw = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                if raw.is_null() {
                    break;
                }
                let thread = OwnedHandle::from_raw_handle(raw);
                if ResumeThread(thread.as_raw_handle()) == 1 {
                    return Ok(());
                }
                break;
            }
            found = Thread32Next(snapshot.as_raw_handle(), &mut entry);
        }
    }
    Err(START_ERROR.into())
}

pub struct Brain {
    child: Child,
    job: Option<OwnedHandle>,
}

impl Drop for Brain {
    fn drop(&mut self) {
        drop(self.job.take());
        // Also handles assignment failure before the child joined our job.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Serialize)]
struct Init<'a> {
    provider: &'a str,
    key: Option<&'a str>,
    app_notes: bool,
    memory: bool,
    recent: bool,
    routine: Option<&'a Routine>,
}

impl Brain {
    pub fn start(
        settings: &Settings,
        routine: Option<&Routine>,
        cancelled: Arc<AtomicBool>,
    ) -> Result<(Self, Pipe), String> {
        settings.validate()?;
        let key = if settings.provider.uses_api_key() {
            Some(credentials::read(settings.provider)?.ok_or("Save an API key for this provider in Settings.")?)
        } else {
            None
        };
        let provider = settings.spec();
        let init = Zeroizing::new(
            serde_json::to_vec(&Init {
                provider: &provider,
                key: key.as_ref().map(|s| s.as_str()),
                app_notes: settings.privacy.notes,
                memory: settings.privacy.memory,
                recent: settings.privacy.recent,
                routine,
            })
            .map_err(|_| START_ERROR)?,
        );
        drop(key);
        let (brain, mut pipe) = Self::for_profile(cancelled, &settings.profile)?;
        pipe.send(1, init)?;
        let deadline = Instant::now() + Duration::from_secs(if provider.starts_with("chatgpt:") { 75 } else { 20 });
        while Instant::now() < deadline {
            if pipe.cancelled.load(Ordering::Acquire) {
                return Err("Startup cancelled.".into());
            }
            match pipe.recv(Duration::from_millis(40)) {
                Ok(None) => continue,
                Ok(Some(Incoming::Text(s))) if s == format!("powerdive-ready/1 {provider}") => return Ok((brain, pipe)),
                Ok(Some(Incoming::Text(s))) => {
                    let response: serde_json::Value = serde_json::from_str(&s).map_err(|_| START_ERROR)?;
                    return Err(response["error"].as_str().unwrap_or(START_ERROR).to_owned());
                }
                _ => return Err(START_ERROR.into()),
            }
        }
        Err("The local brain took too long to start. Try again.".into())
    }

    pub fn spawn(cancelled: Arc<AtomicBool>) -> Result<(Self, Pipe), String> {
        Self::spawn_child(cancelled, |_| {})
    }

    pub fn for_profile(cancelled: Arc<AtomicBool>, profile: &str) -> Result<(Self, Pipe), String> {
        if profile.is_empty() {
            return Self::spawn(cancelled);
        }
        if !crate::settings::profiles().iter().any(|n| n == profile) {
            return Err("This Codex profile is unavailable.".into());
        }
        let home = PathBuf::from(env::var_os("USERPROFILE").ok_or(START_ERROR)?).join(profile);
        Self::spawn_child(cancelled, |command| {
            command.env("CODEX_HOME", home);
        })
    }

    fn spawn_child(cancelled: Arc<AtomicBool>, configure: impl FnOnce(&mut Command)) -> Result<(Self, Pipe), String> {
        if cancelled.load(Ordering::Acquire) {
            return Err("Cancelled.".into());
        }
        let python = interpreter()?;
        let job = job()?;
        let mut command = Command::new(&python);
        command
            .args(["-I", "-B", "-c", include_str!("bridge.py")])
            .env_clear()
            .current_dir(python.parent().ok_or(NO_PYTHON)?)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
        // Never inherit alternate provider URLs, proxies, keys or Python paths.
        for var in [
            "SystemRoot",
            "WINDIR",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "TEMP",
            "TMP",
        ] {
            if let Some(value) = env::var_os(var) {
                command.env(var, value);
            }
        }
        // Keep the CLI profile selection without reading or copying its credentials.
        if let (Some(local), Some(user)) = (env::var_os("LOCALAPPDATA"), env::var_os("USERPROFILE")) {
            let profile = PathBuf::from(local).join("in.yash0.powerdive.windows/codex-profile");
            if let Ok(name) = std::fs::read_to_string(profile) {
                let name = name.trim();
                if crate::settings::valid_profile(name) {
                    command.env("CODEX_HOME", PathBuf::from(user).join(name));
                }
            }
        }
        configure(&mut command);
        let child = command.spawn().map_err(|_| START_ERROR)?;
        // SAFETY: both handles are live, owned by this scope.
        let assigned = unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) };
        let mut brain = Self { child, job: Some(job) };
        if assigned == 0 {
            return Err("Windows could not supervise the local brain. No data was shared.".into());
        }
        resume_child(brain.child.id())?;
        let mut stderr = brain.child.stderr.take().ok_or(START_ERROR)?;
        let reader = brain.child.stdout.take().ok_or(START_ERROR)?;
        let writer = brain.child.stdin.take().ok_or(START_ERROR)?;
        let pipe = Pipe::new(reader, writer, cancelled)?;
        let diagnostics = pipe.diagnostics.clone();
        thread::Builder::new()
            .name("brain-stderr".into())
            .spawn(move || {
                let mut buf = Zeroizing::new([0u8; 1024]);
                while let Ok(n) = stderr.read(&mut *buf) {
                    if n == 0 {
                        break;
                    }
                    let mut tail = diagnostics.lock().unwrap_or_else(|e| e.into_inner());
                    let excess = (tail.len() + n).saturating_sub(8192);
                    tail.drain(..excess);
                    tail.extend(&buf[..n]);
                }
            })
            .map_err(|_| START_ERROR)?;
        Ok((brain, pipe))
    }
}

type Packet = (u8, Zeroizing<Vec<u8>>, Arc<AtomicBool>);

/// Each direction has its own I/O thread. A blocked Python read or write
/// cannot strand the session inside a synchronous pipe operation. Bounded
/// channels fail closed on backpressure. Closing the job unblocks both pipes.
pub struct Pipe {
    sender: SyncSender<Packet>,
    diagnostics: Arc<Mutex<VecDeque<u8>>>,
    receiver: Receiver<Incoming>,
    cancelled: Arc<AtomicBool>,
}

fn read_packet(reader: &mut impl Read) -> Option<Incoming> {
    let mut header = [0u8; 5];
    reader.read_exact(&mut header).ok()?;
    let len = u32::from_be_bytes(header[1..].try_into().ok()?) as usize;
    if len > MAX_PACKET || !matches!(header[0], 1 | 2) {
        return None;
    }
    let mut data = vec![0; len];
    reader.read_exact(&mut data).ok()?;
    Some(if header[0] == 1 {
        Incoming::Text(String::from_utf8(data).ok()?)
    } else {
        Incoming::Binary(data)
    })
}

impl Pipe {
    fn new(
        mut reader: impl Read + Send + 'static,
        mut writer: impl Write + Send + 'static,
        cancelled: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let (in_tx, receiver) = mpsc::sync_channel(32);
        let (sender, out_rx) = mpsc::sync_channel::<Packet>(24);
        thread::Builder::new()
            .name("brain-read".into())
            .spawn(move || {
                while let Some(packet) = read_packet(&mut reader) {
                    if in_tx.send(packet).is_err() {
                        break;
                    }
                }
            })
            .map_err(|_| START_ERROR)?;

        thread::Builder::new()
            .name("brain-write".into())
            .spawn(move || {
                for (kind, packet, stop) in out_rx {
                    if stop.load(Ordering::Acquire)
                        || writer.write_all(&[kind]).is_err()
                        || writer.write_all(&(packet.len() as u32).to_be_bytes()).is_err()
                        || writer.write_all(&packet).is_err()
                        || writer.flush().is_err()
                    {
                        break;
                    }
                }
            })
            .map_err(|_| START_ERROR)?;
        Ok(Self {
            sender,
            diagnostics: Arc::default(),
            receiver,
            cancelled,
        })
    }

    pub fn attach(&mut self, cancelled: Arc<AtomicBool>) {
        self.cancelled = cancelled;
    }

    // Never expose raw stderr (which may include private data) to the webview.
    fn disconnected(&self) -> String {
        let mut tail = self.diagnostics.lock().unwrap_or_else(|e| e.into_inner());
        let message = String::from_utf8_lossy(tail.make_contiguous());
        let trimmed = message.trim();
        if !trimmed.is_empty() {
            crate::diagnostics::record("brain.stderr", "error", serde_json::json!({ "tail": trimmed }));
        }
        for kind in [
            "ModuleNotFoundError",
            "ImportError",
            "MemoryError",
            "SyntaxError",
            "PermissionError",
        ] {
            if message.contains(kind) {
                return format!("{LOST} Python reported {kind}.");
            }
        }
        LOST.into()
    }

    fn send(&self, kind: u8, data: Zeroizing<Vec<u8>>) -> Result<(), String> {
        if data.len() > MAX_PACKET || self.cancelled.load(Ordering::Acquire) {
            return Err("Transport stopped or packet too large.".into());
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut packet = (kind, data, self.cancelled.clone());
        loop {
            match self.sender.try_send(packet) {
                Ok(()) => return Ok(()),
                Err(mpsc::TrySendError::Full(p))
                    if Instant::now() < deadline && !self.cancelled.load(Ordering::Acquire) =>
                {
                    packet = p;
                    thread::sleep(Duration::from_millis(4));
                }
                Err(_) => return Err(self.disconnected()),
            }
        }
    }
}

impl Transport for Pipe {
    fn send_text(&mut self, text: String) -> Result<(), String> {
        self.send(1, Zeroizing::new(text.into_bytes()))
    }
    fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), String> {
        self.send(2, Zeroizing::new(bytes))
    }
    fn recv(&mut self, timeout: Duration) -> Result<Option<Incoming>, String> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err("Stopped.".into());
        }
        match self.receiver.recv_timeout(timeout) {
            Ok(data) => Ok(Some(data)),
            Err(RecvTimeoutError::Timeout) => Ok(None),
            Err(RecvTimeoutError::Disconnected) => Err(self.disconnected()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    #[ignore = "set POWERDIVE_DESKTOP_PYTHON to an installed debug interpreter"]
    fn private_library_survives_restart_and_deletes_only_requested_data() {
        let profile = tempfile::tempdir().unwrap();
        let call = |request: Value| -> Result<Value, String> {
            let (_brain, mut pipe) = Brain::spawn_child(Arc::default(), |command| {
                for key in ["USERPROFILE", "LOCALAPPDATA", "APPDATA"] {
                    command.env(key, profile.path());
                }
            })?;
            crate::library::request(&mut pipe, request)
        };
        let record = json!({"text":"Find a report", "status":"Completed", "demo":false, "routine":false});
        call(json!({"action":"record","record":record})).unwrap();
        assert!(call(json!({"action":"record","record":{"text":"remember my password"}})).is_err());
        let history = call(json!({"action":"history"})).unwrap();
        assert_eq!(history.as_array().unwrap().len(), 1);
        assert_eq!(history[0]["text"], record["text"]);
        assert!(profile.path().join("Powerdive/brain/desktop.sqlite3").is_file());
        let prefs = "Prefer concise replies";
        call(json!({"action":"saveMemory","text":prefs})).unwrap();
        assert!(call(json!({"action":"saveMemory","text":"api key"})).is_err());
        let note = json!({"action":"addNote","app":"Example.exe","line":"Use outline view"});
        call(note.clone()).unwrap();
        assert!(call(note).is_err());
        assert_eq!(
            call(json!({"action":"notes"})).unwrap()["Example.exe"][0],
            "Use outline view"
        );
        let plan = json!({"target":"Example","request":"Find a report","steps":[{"action":"press","role":"button","label":"Search"}]});
        let save = json!({"action":"saveRoutine","name":"Weekly","candidate":plan});
        call(save.clone()).unwrap();
        assert!(call(save).is_err());
        assert_eq!(
            call(json!({"action":"findRoutine", "text":"run weekly."})).unwrap()["name"],
            "Weekly"
        );
        assert!(
            call(json!({"action":"findRoutine", "text":"run weekly report"}))
                .unwrap()
                .is_null()
        );
        assert_eq!(
            call(json!({"action":"getRoutine","name":"Weekly"})).unwrap()["plan"],
            plan
        );
        let edit = json!({"action":"editRoutine","name":"Weekly","new_name":"Daily","goal":"Find a memo"});
        let edited = call(edit).unwrap();
        assert_eq!(edited[0]["plan"]["steps"], json!([{"action":"plan"}]));
        assert!(call(json!({"action":"getRoutine","name":"Weekly"})).is_err());
        assert_eq!(
            call(json!({"action":"deleteRoutine","name":"Daily"})).unwrap(),
            json!([])
        );
        assert_eq!(
            call(json!({"action":"removeNotes","app":"Example"})).unwrap(),
            json!({})
        );
        assert_eq!(
            call(json!({"action":"deleteHistory","id":history[0]["id"]})).unwrap(),
            json!([])
        );
        assert_eq!(call(json!({"action":"memory"})).unwrap(), prefs);
        assert_eq!(call(json!({"action":"saveMemory","text":""})).unwrap(), "");
        assert_eq!(call(json!({"action":"memory"})).unwrap(), "");
    }

    #[test]
    #[ignore = "set POWERDIVE_DESKTOP_PYTHON to an installed debug interpreter"]
    fn routine_replay_uses_the_named_control_on_a_private_fixture() {
        use powerdive_client_core::{
            fakes,
            privacy::{AxNode, CaptureScope, TargetBinding},
            protocol::{BrainEvent, Mode},
            session::{Client, ClientConfig},
        };
        let routine = Routine {
            name: "Weekly".into(),
            plan: json!({"target":"Example","request":"Find a report","steps":[{"action":"press","role":"button","label":"Search"}]}),
        };
        let (_brain, transport) = Brain::start(&Settings::default(), Some(&routine), Arc::default()).unwrap();
        let binding = TargetBinding {
            pid: 42,
            start_time: 1234,
        };
        let (backends, fake) = fakes::backends(Some(binding));
        fake.tree.borrow_mut().push(AxNode {
            role: "button".into(),
            title: Some("Search".into()),
            enabled: true,
            owner: Some(binding),
            rect: [600, 300, 80, 30],
            ..Default::default()
        });
        let mut cfg = ClientConfig::new(powerdive_windows::CLIENT_NAME);
        cfg.mode = Mode::DryRun;
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding,
            name: "Example".into(),
        };
        let mut client = Client::new(cfg, transport, backends).require_local_prompt();
        client.start(Duration::from_secs(5)).unwrap();
        assert!(client.capture_once().unwrap());
        client.send_text("Run Weekly").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(Instant::now() < deadline, "Routine timed out");
            match client.pump(Duration::from_millis(100)).unwrap() {
                Some(BrainEvent::TaskUpdated(t)) => {
                    assert_eq!(t.origin.as_deref(), Some("user"));
                    assert_ne!(t.state, "stopped");
                    if t.state == "done" {
                        break;
                    }
                }
                Some(BrainEvent::Error(e)) => panic!("Fixture failed: {}", e.message),
                _ => {}
            }
        }
        assert!(
            client.said.is_empty(),
            "The demo planner ran instead of the named routine"
        );
        assert_eq!(client.results.len(), 1);
        assert!(client.results[0].ok);
        assert!(fake.acted.borrow().is_empty() && fake.posted.borrow().is_empty());
    }

    #[test]
    fn warm_pipe_follows_adopted_token() {
        let old = Arc::new(AtomicBool::new(false));
        let mut pipe = Pipe::new(std::io::empty(), std::io::sink(), old.clone()).unwrap();
        let task = Arc::new(AtomicBool::new(false));
        pipe.attach(task.clone());
        old.store(true, Ordering::Release);
        pipe.send_text("hello".into()).unwrap();
        task.store(true, Ordering::Release);
        assert!(pipe.send_text("late".into()).is_err());
        assert!(pipe.recv(Duration::ZERO).is_err());
    }

    #[test]
    fn malformed_packets_are_rejected() {
        for data in [
            &[1, 255, 255, 255, 255][..],
            &[3, 0, 0, 0, 0],
            &[1, 0, 0, 0, 1, 255],
            &[2, 0, 0, 0, 2, 1],
        ] {
            assert!(read_packet(&mut &data[..]).is_none());
        }
        assert_eq!(
            read_packet(&mut &[2, 0, 0, 0, 1, 255][..]),
            Some(Incoming::Binary(vec![255]))
        );
        assert_eq!(
            read_packet(&mut &[1, 0, 0, 0, 2, 104, 105][..]),
            Some(Incoming::Text("hi".into()))
        );
    }

    #[test]
    fn launch_rejects_relative_paths_and_other_executables() {
        assert!(checked_interpreter("python.exe".into()).is_err());
        assert!(checked_interpreter(env::current_exe().unwrap()).is_err());
    }

    #[test]
    #[ignore = "set POWERDIVE_DESKTOP_PYTHON to an installed debug interpreter"]
    fn private_brain_roundtrip() {
        use powerdive_client_core::{
            fakes,
            protocol::{BrainEvent, Mode},
            session::{Client, ClientConfig},
        };
        let (brain, transport) = Brain::start(&Settings::default(), None, Arc::default()).unwrap();
        let (backends, fake) = fakes::backends(None);
        let mut cfg = ClientConfig::new(powerdive_windows::CLIENT_NAME);
        cfg.mode = Mode::DryRun;
        let mut client = Client::new(cfg, transport, backends);
        let created = client.start(Duration::from_secs(5)).unwrap();
        assert_eq!(created.provider.as_deref(), Some("fake:demo"));
        assert_eq!(created.decider.as_deref(), Some("local"));
        assert!(client.capture_once().unwrap());
        client.send_text("Show a dry run").unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            assert!(Instant::now() < deadline, "the fixture task timed out");
            if let Some(BrainEvent::TaskUpdated(t)) = client.pump(Duration::from_millis(100)).unwrap() {
                if t.state == "done" {
                    break;
                }
                assert_ne!(t.state, "stopped");
            }
        }
        assert!(!client.said.is_empty());
        assert!(fake.posted.borrow().is_empty());
        drop(brain);
        assert!(matches!(
            client.pump(Duration::from_secs(2)),
            Err(_) | Ok(Some(BrainEvent::Label(_)))
        ));
    }
}

// Opt-in live smoke test using the bundled synthetic image and fake input only.
#[cfg(test)]
#[test]
fn live_luna_desktop_fixture() {
    live_model_fixture("gpt-6-luna", "POWERDIVE_LIVE_LUNA_FIXTURE");
}

#[cfg(test)]
#[test]
fn live_terra_desktop_fixture() {
    live_model_fixture("gpt-6.1-terra", "POWERDIVE_LIVE_TERRA_FIXTURE");
}

#[cfg(test)]
fn live_model_fixture(model: &str, flag: &str) {
    if std::env::var(flag).as_deref() != Ok("1") {
        return;
    }
    use powerdive_client_core::{
        fakes,
        protocol::{BrainEvent, Mode},
        session::{Client, ClientConfig},
    };
    let settings = Settings {
        provider: crate::settings::Provider::Chatgpt,
        model: model.into(),
        ..Settings::default()
    };
    let (_brain, transport) = Brain::start(&settings, None, Arc::default()).unwrap();
    // A prepared worker must survive beyond the normal 10-second handshake.
    thread::sleep(Duration::from_secs(11));
    let (backends, fake) = fakes::backends(None);
    let mut cfg = ClientConfig::new(powerdive_windows::CLIENT_NAME);
    cfg.mode = Mode::Drive;
    cfg.drive_consent = true;
    let mut client = Client::new(cfg, transport, backends);
    client.start(Duration::from_secs(10)).unwrap();
    client.capture_once().unwrap();
    client
        .send_text("What color is the rectangle? Answer aloud in a single word and finish.")
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(35);
    while Instant::now() < deadline {
        match client.pump(Duration::from_millis(100)).unwrap() {
            Some(BrainEvent::TaskUpdated(t)) if t.state == "done" || t.state == "stopped" => break,
            Some(BrainEvent::Error(e)) => panic!("{e:?}"),
            _ => {}
        }
    }
    assert!(fake.posted.borrow().is_empty());
    assert!(
        format!("{:?}", client.said).to_lowercase().contains("blue"),
        "{:?}",
        client.said
    );
}
