//! Rust-only worker boundary. No raw commands, screenshots or accessibility
//! values cross into the shell. Each worker owns one immutable sharing scope.

use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use freefall_client_core::backend::Backends;
use freefall_client_core::fakes;
use freefall_client_core::privacy::CaptureScope;
pub use freefall_client_core::protocol::Mode;
use freefall_client_core::protocol::{
    BrainEvent, ConfirmRequest, InkDraw, LabelUpdated, Say, SessionCreated, TaskUpdated,
};
use freefall_client_core::safety::{ConfirmPolicy, StopToken};
use freefall_client_core::session::{Client, ClientConfig, UserMonitor};
use freefall_client_core::transport::{Transport, WsTransport};

const START_TIMEOUT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(25);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub name: String,
    pub pid: u32,
    pub start_time: u64,
}

#[derive(Clone, Debug)]
pub enum Scope {
    Demo,
    Private(App),
    FullScreen { display: u32 },
}

#[derive(Clone, Debug)]
pub struct Config {
    pub brain: String,
    pub mode: Mode,
    pub scope: Scope,
}

#[derive(Debug, Clone)]
pub enum Event {
    Ready(SessionCreated),
    Task(TaskUpdated),
    Label(LabelUpdated),
    Say(Say),
    Draw(InkDraw),
    Confirm(ConfirmRequest),
    ConfirmClosed {
        confirm_id: String,
    },
    Result {
        cmd_id: String,
        ok: bool,
        error: Option<String>,
    },
    Error(String),
    Stopped,
}

/// Return visible app instances, never window titles or absolute image paths.
#[cfg(windows)]
pub fn apps() -> Vec<App> {
    use crate::win::probe;
    let mut seen = std::collections::HashSet::new();
    let mut apps = Vec::new();
    for (_, window) in probe::windows() {
        let owner = window.owner;
        if !window.on_screen || owner.pid == std::process::id() || !seen.insert(owner) {
            continue;
        }
        let Some(image) = probe::image_path(owner.pid) else {
            continue;
        };
        if crate::winlist::is_frame_host_image(&image) || probe::start_time(owner.pid) != Some(owner.start_time) {
            continue;
        }
        let Some(name) = std::path::Path::new(&image).file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        apps.push(App {
            name: name.into(),
            pid: owner.pid,
            start_time: owner.start_time,
        });
    }
    apps
}

#[cfg(not(windows))]
pub fn apps() -> Vec<App> {
    Vec::new()
}

enum Command {
    Prompt(String),
    Confirm(String, bool),
}

#[derive(Default)]
struct State {
    ready: bool,
    busy: bool,
    // Taken on enqueue. Even two simultaneous UI clicks can send only one reply.
    pending: Option<String>,
}

pub struct Session {
    tx: SyncSender<Command>,
    stop: StopToken,
    state: Arc<Mutex<State>>,
    worker: Option<JoinHandle<Result<(), String>>>,
}

impl Session {
    pub fn prompt(&self, text: String) -> Result<(), String> {
        if text.trim().is_empty() {
            return Err("empty request".into());
        }
        let mut state = self.state.lock().map_err(|_| "session unavailable")?;
        self.stop.check()?;
        if !state.ready || state.busy {
            return Err("session not ready or task already running".into());
        }
        self.tx
            .try_send(Command::Prompt(text))
            .map_err(|_| "session unavailable")?;
        state.busy = true;
        Ok(())
    }

    pub fn confirm(&self, confirm_id: String, approved: bool) -> Result<(), String> {
        let mut state = self.state.lock().map_err(|_| "session unavailable")?;
        self.stop.check()?;
        if state.pending.as_ref() != Some(&confirm_id) {
            return Err("no matching confirmation".into());
        }
        self.tx
            .try_send(Command::Confirm(confirm_id, approved))
            .map_err(|_| "session unavailable")?;
        state.pending = None;
        Ok(())
    }

    pub fn stop(&self) {
        self.stop.stop();
    }

    pub fn is_finished(&self) -> bool {
        self.worker.as_ref().is_none_or(JoinHandle::is_finished)
    }

    pub fn join(mut self) -> Result<(), String> {
        self.worker
            .take()
            .expect("session owns worker")
            .join()
            .map_err(|_| "session worker panicked")?
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn start(config: Config, emit: impl FnMut(Event) + Send + 'static) -> Result<Session, String> {
    let url = config.brain.clone();
    spawn(config, move || WsTransport::connect(&url, START_TIMEOUT), emit)
}

/// The managed shell supplies a private transport. No URL is parsed or opened.
pub fn start_with_transport<T: Transport + Send + 'static>(
    config: Config,
    transport: T,
    emit: impl FnMut(Event) + Send + 'static,
) -> Result<Session, String> {
    spawn(config, move || Ok(transport), emit)
}

fn spawn<T: Transport>(
    config: Config,
    connect: impl FnOnce() -> Result<T, String> + Send + 'static,
    mut emit: impl FnMut(Event) + Send + 'static,
) -> Result<Session, String> {
    match (&config.scope, config.mode) {
        (_, Mode::Drive) => return Err("drive mode awaits native validation and session consent".into()),
        (Scope::Demo, mode) if mode != Mode::DryRun => return Err("demo requires dry-run mode".into()),
        (Scope::FullScreen { .. }, Mode::Background) => return Err("background mode requires one app".into()),
        (Scope::FullScreen { display: 0 }, _) => return Err("invalid display".into()),
        _ => {}
    }
    let (tx, rx) = sync_channel(2);
    let stop = StopToken::default();
    let state = Arc::new(Mutex::new(State::default()));
    let worker_stop = stop.clone();
    let worker_state = state.clone();
    let worker = thread::Builder::new()
        .name("freefall-session".into())
        .spawn(move || {
            let result = connect().and_then(|t| run(config, t, &rx, &worker_stop, &worker_state, &mut emit));
            let result = if worker_stop.stopped() { Ok(()) } else { result };
            worker_stop.stop();
            if let Err(e) = &result {
                emit(Event::Error(e.clone()));
            }
            emit(Event::Stopped);
            result
        })
        .map_err(|e| e.to_string())?;
    Ok(Session {
        tx,
        stop,
        state,
        worker: Some(worker),
    })
}

#[cfg(windows)]
fn native(scope: &Scope, stop: &StopToken) -> Result<(Backends, CaptureScope, UserMonitor), String> {
    use crate::win;
    use freefall_client_core::privacy::{TargetBinding, private_display};
    win::init()?;
    let target = match scope {
        Scope::Private(app) if apps().contains(app) => Some(TargetBinding {
            pid: app.pid,
            start_time: app.start_time,
        }),
        Scope::Private(_) => return Err("selected app closed or changed, select it again".into()),
        Scope::FullScreen { .. } => None,
        Scope::Demo => unreachable!(),
    };
    let b = win::backends_with_stop(target, stop.clone())?;
    let scope = match scope {
        Scope::Private(app) => {
            let binding = target.expect("validated app");
            let display = private_display(binding, &b.capture.displays(), &b.capture.windows())
                .ok_or("selected app has no visible window")?;
            CaptureScope::Private {
                display,
                binding,
                name: app.name.clone(),
            }
        }
        Scope::FullScreen { display } => CaptureScope::FullScreen { display: *display },
        Scope::Demo => unreachable!(),
    };
    let monitor = win::monitor::Monitor::start_with_stop(stop.clone())?;
    Ok((b, scope, Box::new(move || monitor.drain())))
}

#[cfg(not(windows))]
fn native(_: &Scope, _: &StopToken) -> Result<(Backends, CaptureScope, UserMonitor), String> {
    Err("native capture requires Windows".into())
}

fn run<T: Transport>(
    config: Config,
    transport: T,
    rx: &Receiver<Command>,
    stop: &StopToken,
    state: &Mutex<State>,
    emit: &mut impl FnMut(Event),
) -> Result<(), String> {
    stop.check()?;
    let mut cfg = ClientConfig::new(crate::CLIENT_NAME);
    cfg.mode = config.mode;
    cfg.confirm = ConfirmPolicy::Prompt;
    let (b, scope, monitor): (Backends, _, UserMonitor) = match config.scope {
        Scope::Demo => (
            fakes::backends(None).0,
            CaptureScope::FullScreen { display: 1 },
            Box::new(Vec::new),
        ),
        ref scope => native(scope, stop)?,
    };
    cfg.scope = scope;
    let mut c = Client::new(cfg, transport, b)
        .with_stop_token(stop.clone())
        .require_local_prompt();
    c.set_user_monitor(monitor);
    let created = c.start(START_TIMEOUT)?;
    if !c.capture_once()? {
        return Err("no shareable frame from the selected app".into());
    }
    state.lock().unwrap().ready = true;
    emit(Event::Ready(created));
    let mut last_frame = Instant::now();
    let mut pending = None;
    let mut active = None;
    while !stop.stopped() {
        c.poll_user()?;
        if stop.stopped() {
            break;
        }
        if let Ok(cmd) = rx.try_recv() {
            match cmd {
                Command::Prompt(text) => {
                    if last_frame.elapsed() >= Duration::from_millis(250) {
                        refresh(&mut c)?;
                        last_frame = Instant::now();
                    }
                    c.send_text(&text)?;
                }
                Command::Confirm(id, approve) => {
                    c.confirm(&id, approve)?;
                }
            }
        }
        let event = c.pump(POLL)?;
        if pending.is_some() && c.pending_confirmation().is_none() {
            state.lock().unwrap().pending = None;
            emit(Event::ConfirmClosed {
                confirm_id: pending.take().unwrap(),
            });
        }
        match event {
            Some(BrainEvent::TaskUpdated(t)) => {
                if t.state == "active" {
                    active = Some(t.task_id.clone());
                } else if matches!(t.state.as_str(), "done" | "stopped") && active.as_ref() == Some(&t.task_id) {
                    active = None;
                    state.lock().unwrap().busy = false;
                }
                emit(Event::Task(t));
            }
            Some(BrainEvent::Label(l)) => emit(Event::Label(l)),
            Some(BrainEvent::Say(s)) => emit(Event::Say(s)),
            Some(BrainEvent::Draw(d)) => emit(Event::Draw(d)),
            Some(BrainEvent::Error(e)) => {
                if active.is_none() {
                    state.lock().unwrap().busy = false;
                }
                emit(Event::Error(e.message));
            }
            Some(BrainEvent::ConfirmRequest(_)) => {
                if let Some(request) = c.pending_confirmation().cloned() {
                    pending = Some(request.confirm_id.clone());
                    state.lock().unwrap().pending = pending.clone();
                    emit(Event::Confirm(request));
                }
            }
            _ => {}
        }
        for r in c.results.drain(..) {
            emit(Event::Result {
                cmd_id: r.cmd_id,
                ok: r.ok,
                error: r.error,
            });
        }
        // The CLI accumulates a transcript. The desktop consumes events as they arrive.
        c.log.clear();
        c.labels.clear();
        c.said.clear();
        if !stop.stopped() && state.lock().unwrap().busy && last_frame.elapsed() >= Duration::from_secs(1) {
            refresh(&mut c)?;
            last_frame = Instant::now();
        }
    }
    c.stop()
}

fn refresh<T: Transport>(c: &mut Client<T>) -> Result<(), String> {
    if !c.capture_once()? {
        return Err("sharing stopped because the selected app is unavailable".into());
    }
    Ok(())
}
