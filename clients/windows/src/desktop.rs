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
const FOCUS_TIMEOUT: Duration = Duration::from_secs(15);
const CONSENT_TTL: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub name: String,
    pub pid: u32,
    pub start_time: u64,
}

/// A user-only picker action, outside any worker or model command. Never
/// pass a planner string, executable path, argument or URL to this API.
pub fn open_local(name: &str) -> Result<(), String> {
    crate::launch::open(name)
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

/// Created only by the Rust host after reviewing a single private request.
/// Consumed on start. No Clone, serde, URL or CLI equivalent.
pub struct DriveConsent {
    app: App,
    issued: Instant,
}

impl DriveConsent {
    pub fn for_app(app: App) -> Self {
        Self {
            app,
            issued: Instant::now(),
        }
    }
}

#[derive(Default)]
pub struct Options {
    pub overlays: bool,
    pub companion: bool,
    pub drive_consent: Option<DriveConsent>,
}

impl Options {
    fn validate(&self, config: &Config) -> Result<(), String> {
        match (&config.scope, config.mode, &self.drive_consent) {
            (Scope::Private(app), Mode::Drive, Some(token))
                if token.app == *app && token.issued.elapsed() < CONSENT_TTL => {}
            (_, Mode::Drive, _) => return Err("drive needs fresh consent for the selected app".into()),
            (_, _, Some(_)) => return Err("drive consent in a non-drive session".into()),
            (Scope::Demo, mode, _) if mode != Mode::DryRun => return Err("demo requires dry-run mode".into()),
            (Scope::FullScreen { .. }, Mode::Background, _) => return Err("background mode requires one app".into()),
            (Scope::FullScreen { display: 0 }, _, _) => return Err("invalid display".into()),
            _ => {}
        }
        if self.overlays && !matches!(config.scope, Scope::Private(_)) || self.companion && !self.overlays {
            return Err("overlays and companion require a private overlay session".into());
        }
        Ok(())
    }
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
    PauseDrawing(bool),
    ClearDrawings,
}

#[derive(Default)]
struct State {
    ready: bool,
    busy: bool,
    // Drive consent covers exactly one prompt, even if the caller keeps the session alive.
    one_shot: bool,
    // Taken on enqueue. Even two simultaneous UI clicks can send only one reply.
    pending: Option<String>,
}

pub struct Session {
    tx: SyncSender<Command>,
    overlays: bool,
    stop: StopToken,
    requested_stop: StopToken,
    state: Arc<Mutex<State>>,
    worker: Option<JoinHandle<Result<(), String>>>,
}

impl Session {
    pub fn set_drawing_paused(&self, paused: bool) -> Result<(), String> {
        self.overlay_control(Command::PauseDrawing(paused))
    }

    pub fn clear_drawings(&self) -> Result<(), String> {
        self.overlay_control(Command::ClearDrawings)
    }

    fn overlay_control(&self, command: Command) -> Result<(), String> {
        self.stop.check()?;
        if !self.overlays {
            return Err("drawing is disabled".into());
        }
        self.tx.try_send(command).map_err(|_| "session unavailable".into())
    }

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
        if state.one_shot {
            state.ready = false;
        }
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
        self.requested_stop.stop();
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
    spawn(
        config,
        Options::default(),
        move || WsTransport::connect(&url, START_TIMEOUT),
        emit,
    )
}

/// The managed shell supplies a private transport. No URL is parsed or opened.
pub fn start_with_transport<T: Transport + Send + 'static>(
    config: Config,
    transport: T,
    emit: impl FnMut(Event) + Send + 'static,
) -> Result<Session, String> {
    start_with_options(config, transport, Options::default(), emit)
}

pub fn start_with_options<T: Transport + Send + 'static>(
    config: Config,
    transport: T,
    options: Options,
    emit: impl FnMut(Event) + Send + 'static,
) -> Result<Session, String> {
    spawn(config, options, move || Ok(transport), emit)
}

fn spawn<T: Transport>(
    config: Config,
    options: Options,
    connect: impl FnOnce() -> Result<T, String> + Send + 'static,
    mut emit: impl FnMut(Event) + Send + 'static,
) -> Result<Session, String> {
    options.validate(&config)?;
    let overlays = options.overlays;
    let (tx, rx) = sync_channel(8);
    let stop = StopToken::default();
    let requested_stop = StopToken::default();
    let state = Arc::new(Mutex::new(State {
        one_shot: config.mode == Mode::Drive,
        ..State::default()
    }));
    let worker_stop = stop.clone();
    let worker_requested_stop = requested_stop.clone();
    let worker_state = state.clone();
    let worker = thread::Builder::new()
        .name("freefall-session".into())
        .spawn(move || {
            let result = connect().and_then(|t| run(config, options, t, &rx, &worker_stop, &worker_state, &mut emit));
            let result = if worker_requested_stop.stopped()
                || (worker_stop.stopped()
                    && result
                        .as_ref()
                        .is_err_and(|e| e == "session stopped" || e == "input: cancelled"))
            {
                Ok(())
            } else {
                result
            };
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
        overlays,
        stop,
        requested_stop,
        state,
        worker: Some(worker),
    })
}

struct Environment {
    backends: Backends,
    scope: CaptureScope,
    monitor: UserMonitor,
    overlay: Option<Box<dyn freefall_client_core::draw::Overlay>>,
}

#[cfg(windows)]
fn native(scope: &Scope, stop: &StopToken, options: &Options) -> Result<Environment, String> {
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
    let b = win::session_backends(target, stop.clone(), options.drive_consent.is_some())?;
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
    let (tx, clicks) = sync_channel(16);
    let monitor = win::monitor::Monitor::start_session(stop.clone(), options.overlays.then_some(tx))?;
    let overlay = if options.overlays {
        let display = b.capture.display_bounds(scope.display()).ok_or("unknown display")?;
        Some(Box::new(win::overlay::Renderer::start(
            target.ok_or("no_target_app")?,
            display,
            options.companion,
            stop.clone(),
            clicks,
        )?) as Box<dyn freefall_client_core::draw::Overlay>)
    } else {
        None
    };
    Ok(Environment {
        backends: b,
        scope,
        monitor: Box::new(move || monitor.drain()),
        overlay,
    })
}

#[cfg(not(windows))]
fn native(_: &Scope, _: &StopToken, _: &Options) -> Result<Environment, String> {
    Err("native capture requires Windows".into())
}

fn run<T: Transport>(
    config: Config,
    options: Options,
    transport: T,
    rx: &Receiver<Command>,
    stop: &StopToken,
    state: &Mutex<State>,
    emit: &mut impl FnMut(Event),
) -> Result<(), String> {
    stop.check()?;
    let mut cfg = ClientConfig::new(crate::CLIENT_NAME);
    cfg.mode = config.mode;
    cfg.drive_consent = options.drive_consent.is_some();
    cfg.confirm = ConfirmPolicy::Prompt;
    let env = match config.scope {
        Scope::Demo => Environment {
            backends: fakes::backends(None).0,
            scope: CaptureScope::FullScreen { display: 1 },
            monitor: Box::new(Vec::new),
            overlay: None,
        },
        ref scope => native(scope, stop, &options)?,
    };
    cfg.scope = env.scope;
    let drive = cfg.scope.binding().filter(|_| cfg.drive_consent);
    let mut c = Client::new(cfg, transport, env.backends)
        .with_stop_token(stop.clone())
        .require_local_prompt();
    c.set_user_monitor(env.monitor);
    if let Some(overlay) = env.overlay {
        c = c.with_overlay(overlay)?;
    }
    if let Some(target) = drive {
        let deadline = Instant::now() + FOCUS_TIMEOUT;
        while !in_front(target) {
            stop.check()?;
            c.poll_user()?;
            if Instant::now() >= deadline {
                return Err("bring the selected app to the foreground before starting drive".into());
            }
            thread::sleep(POLL);
        }
    }
    let created = c.start(START_TIMEOUT)?;
    if !c.capture_once()? {
        return Err("no shareable frame from the selected app".into());
    }
    state.lock().unwrap().ready = true;
    emit(Event::Ready(created));
    let mut last_frame = Instant::now();
    let mut pending = None;
    let mut approval: Option<(String, Instant)> = None;
    let mut active = None;
    while !stop.stopped() {
        c.poll_user()?;
        if stop.stopped() {
            break;
        }
        if let Some(target) = drive {
            if let Some((id, deadline)) = &approval {
                let front = in_front(target);
                if front || Instant::now() >= *deadline {
                    c.confirm(id, front && Instant::now() < *deadline)?;
                    approval = None;
                }
            }
            if c.pending_confirmation().is_none() && !in_front(target) {
                return Err("drive stopped because the selected app lost focus".into());
            }
        }
        if let Ok(cmd) = rx.try_recv() {
            match cmd {
                Command::PauseDrawing(paused) => c.set_drawing_paused(paused)?,
                Command::ClearDrawings => c.clear_drawings()?,
                Command::Prompt(text) => {
                    if options
                        .drive_consent
                        .as_ref()
                        .is_some_and(|t| t.issued.elapsed() >= CONSENT_TTL)
                    {
                        return Err("drive consent expired before the request".into());
                    }
                    if last_frame.elapsed() >= Duration::from_millis(250) {
                        refresh(&mut c)?;
                        last_frame = Instant::now();
                    }
                    c.send_text(&text)?;
                }
                Command::Confirm(id, approve) => {
                    if approve && drive.is_some() && c.pending_confirmation().is_some_and(|r| r.confirm_id == id) {
                        approval = Some((id, Instant::now() + FOCUS_TIMEOUT));
                    } else {
                        c.confirm(&id, approve)?;
                    }
                }
            }
        }
        let event = c.pump(POLL)?;
        if pending.is_some() && c.pending_confirmation().is_none() {
            approval = None;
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

#[cfg(windows)]
fn in_front(target: freefall_client_core::privacy::TargetBinding) -> bool {
    crate::win::input::in_front(target)
}

#[cfg(not(windows))]
fn in_front(_: freefall_client_core::privacy::TargetBinding) -> bool {
    false
}

fn refresh<T: Transport>(c: &mut Client<T>) -> Result<(), String> {
    if !c.capture_once()? {
        return Err("sharing stopped because the selected app is unavailable".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_fresh_matching_consent_allows_private_drive() {
        let app = App {
            name: "example".into(),
            pid: 42,
            start_time: 77,
        };
        let config = Config {
            brain: String::new(),
            scope: Scope::Private(app.clone()),
            mode: Mode::Drive,
        };
        let mut options = Options::default();
        assert!(options.validate(&config).is_err());
        options.drive_consent = Some(DriveConsent::for_app(app.clone()));
        assert!(options.validate(&config).is_ok());
        let mut changed = config.clone();
        changed.scope = Scope::Private(App {
            start_time: 78,
            ..app.clone()
        });
        assert!(options.validate(&changed).is_err());
        for scope in [Scope::Demo, Scope::FullScreen { display: 1 }] {
            changed.scope = scope;
            assert!(options.validate(&changed).is_err());
        }
        for mode in [Mode::DryRun, Mode::Guide, Mode::Background] {
            assert!(options.validate(&Config { mode, ..config.clone() }).is_err());
        }
        options.drive_consent.as_mut().unwrap().issued -= CONSENT_TTL;
        assert!(options.validate(&config).is_err());
        assert!(start(config.clone(), |_| {}).is_err());
        assert!(start_with_transport(config, freefall_client_core::transport::mem_pair().0, |_| {}).is_err());
    }
}
