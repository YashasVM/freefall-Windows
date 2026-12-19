//! One authorization, one managed brain, one immutable scope, one request.
use crate::{
    brain::Brain,
    library::{self, Routine},
    settings::{Provider, Settings},
    training::Turn,
};
use powerdive_client_core::protocol::ConfirmRequest;
use powerdive_windows::desktop::{self, App, Config, Event, Mode, Scope, Session};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

const REVIEW_EXPIRED: &str = "The request changed or expired. Review it again.";
const APPROVAL_EXPIRED: &str = "This action is no longer waiting for approval.";
const BUSY: &str = "Wait for the current operation to finish or stop the running task first.";

#[derive(Clone, Serialize)]
pub struct Choice {
    pub id: String,
    pub name: String,
    pub pid: u32,
}

#[derive(Clone, Serialize)]
pub struct Consent {
    pub id: u32,
    pub scope: String,
    pub mode: Mode,
    pub provider: String,
    pub disclosure: String,
    pub text: String,
    pub demo: bool,
    pub routine: Option<Routine>,
}

pub fn desktop_label(display: u32) -> Result<String, String> {
    let layout = powerdive_windows::win::capture::display_layout();
    match display {
        1 => Ok("Primary desktop".into()),
        desktop::ALL_DISPLAYS if layout.len() > 1 => Ok("All displays".into()),
        n if n > 1 && n as usize <= layout.len() => {
            let [x, y, r, b] = layout[n as usize - 1].0;
            Ok(format!("Display {n} · {}×{} at ({x}, {y})", r - x, b - y))
        }
        _ => Err("Display unavailable. Refresh the desktop selection.".into()),
    }
}

pub fn desktop_scope(label: &str) -> bool {
    matches!(label, "Primary desktop" | "All displays") || label.starts_with("Display ")
}

struct Pending {
    review: Consent,
    scope: Scope,
    settings: Settings,
    expires: Instant,
    drive_consent: Option<desktop::DriveConsent>,
    typed_desktop: bool,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Confirmation {
    pub id: String,
    summary: String,
    #[serde(skip)]
    expires: Instant,
    remaining_ms: u64,
}

impl Confirmation {
    fn new(request: ConfirmRequest) -> Result<Self, String> {
        if !request.countdown_s.is_finite()
            || request.countdown_s <= 0.0
            || request.confirm_id.is_empty()
            || request.summary.trim().is_empty()
            || request.summary.chars().count() > 4096
        {
            return Err("Invalid confirmation. Task stopped without approval.".into());
        }
        let budget = Duration::from_secs_f64(request.countdown_s.min(60.0));
        Ok(Self {
            id: request.confirm_id,
            summary: request.summary,
            expires: Instant::now() + budget,
            remaining_ms: budget.as_millis() as u64,
        })
    }

    fn matches(&self, id: &str) -> bool {
        self.id == id && self.expires > Instant::now()
    }
}

#[derive(Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Performance {
    pub session: Option<String>,
    pub observation: powerdive_client_core::session::CaptureMetrics,
    pub warm: bool,
    pub worker_ms: u64,
    pub ready_ms: u64,
    pub first_result_ms: Option<u64>,
    pub total_ms: u64,
    pub stop_to_join_ms: Option<u64>,
}

#[derive(Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub performance: Performance,
    pub revision: u32,
    pub active: bool,
    pub sharing: bool,
    pub listening: bool,
    pub review: Option<Consent>,
    pub status: String,
    pub replies: Vec<String>,
    pub actions: u32,
    pub failed: u32,
    pub error: Option<String>,
    pub confirmation: Option<Confirmation>,
    pub candidate: Option<Value>,
    pub warning: Option<String>,
    pub paused: bool,
}

struct Active {
    stop: Arc<AtomicBool>,
    session: Option<Session>,
    brain: Option<Brain>,
    accepted: bool,
    stop_requested: Option<Instant>,
}

type Prepared = mpsc::Receiver<Result<(Brain, crate::brain::Pipe), String>>;

#[derive(Default)]
pub struct State {
    pub library_busy: bool,
    pub listening: Option<Arc<AtomicBool>>,
    pub automatic: bool,
    pub live_display: Option<(u32, powerdive_windows::win::capture::DisplayLayout)>,
    prepared: Option<Prepared>,
    pub settings: Settings,
    pub dir: PathBuf,
    pub startup_warning: Option<String>,
    pub voice: Option<crate::voice::Control>,
    serial: u32,
    apps: Vec<(Choice, App)>,
    pending: Option<Pending>,
    active: Option<Active>,
    view: View,
}

impl State {
    pub fn new(dir: PathBuf) -> Self {
        let settings = Settings::load(&dir);
        Self {
            dir,
            startup_warning: settings.as_ref().err().cloned(),
            settings: settings.unwrap_or_default(),
            ..Default::default()
        }
    }

    pub fn snapshot(&self) -> View {
        let mut view = self.view.clone();
        view.listening = self.listening.is_some();
        if let Some(c) = &mut view.confirmation {
            c.remaining_ms = c.expires.saturating_duration_since(Instant::now()).as_millis() as u64;
        }
        view
    }

    pub fn idle(&mut self) -> Result<(), String> {
        if self.listening.is_some() || self.active.is_some() || self.voice.is_some() || self.library_busy {
            return Err(BUSY.into());
        }
        self.pending = None;
        Ok(())
    }

    pub fn choices(&mut self, apps: Vec<App>) -> Result<Vec<Choice>, String> {
        self.idle()?;
        self.serial += 1;
        self.apps = apps
            .into_iter()
            .enumerate()
            .map(|(i, app)| {
                let id = format!("{}-{i}", self.serial);
                (
                    Choice {
                        id,
                        name: app.name.clone(),
                        pid: app.pid,
                    },
                    app,
                )
            })
            .collect();
        Ok(self.apps.iter().map(|(choice, _)| choice.clone()).collect())
    }

    pub fn prepare(&mut self, target: &str, mode: Mode, text: String) -> Result<Consent, String> {
        self.review(target, mode, text, None)
    }

    pub fn restricted_task(&mut self, target: &str, text: String, ids: Vec<String>) -> Result<Consent, String> {
        self.idle()?;
        if ids.is_empty() || ids.len() > 32 {
            return Err("Select 1 to 32 visible apps.".into());
        }
        let apps = ids
            .iter()
            .map(|id| {
                self.apps
                    .iter()
                    .find(|(choice, _)| choice.id == *id)
                    .map(|(_, app)| app.clone())
                    .ok_or("Refresh the list and select the apps again.")
            })
            .collect::<Result<Vec<_>, _>>()?;
        let names = apps
            .iter()
            .map(|a| format!("{} (PID {})", a.name, a.pid))
            .collect::<Vec<_>>()
            .join(", ");
        self.prepare(target, Mode::Drive, text)?;
        let mut pending = self.pending.take().ok_or(REVIEW_EXPIRED)?;
        pending
            .drive_consent
            .as_mut()
            .ok_or("Choose a desktop task.")?
            .restrict_to(apps)?;
        pending.review.disclosure.push_str(&format!(" Direct input targets are limited to {names}. Other windows on the selected display remain visible to the model."));
        let review = pending.review.clone();
        self.pending = Some(pending);
        Ok(review)
    }

    pub fn review(
        &mut self,
        target: &str,
        mode: Mode,
        text: String,
        routine: Option<Routine>,
    ) -> Result<Consent, String> {
        self.idle()?;
        if text.trim().is_empty() || text.chars().count() > 4000 || text.contains('\0') {
            return Err("Enter a request of 1 to 4,000 characters.".into());
        }
        let display = if target == "primary-desktop" {
            Some(1)
        } else {
            target.strip_prefix("desktop:").and_then(|id| id.parse::<u32>().ok())
        };
        let typed_desktop = display.is_some() && mode == Mode::Drive && routine.is_none();
        let demo = target == "demo";
        let settings = if demo {
            let mut offline = Settings::default();
            offline.privacy.history = self.settings.privacy.history;
            offline
        } else {
            self.settings.clone()
        };
        settings.validate()?;
        if settings.provider == Provider::Fake && mode != Mode::DryRun {
            return Err("The scripted demo only runs in Dry run. Select a model in Settings.".into());
        }
        let (scope, label) = if typed_desktop {
            let display = display.unwrap();
            (Scope::FullScreen { display }, desktop_label(display)?)
        } else if demo {
            (Scope::Demo, "Sample workspace".to_owned())
        } else {
            let (_, app) = self
                .apps
                .iter()
                .find(|(choice, _)| choice.id == target)
                .ok_or("Choose a visible app. Refresh if it has been restarted.")?;
            (Scope::Private(app.clone()), format!("{} · PID {}", app.name, app.pid))
        };
        let mut disclosure = if typed_desktop {
            let area = if display == Some(1) {
                "the entire primary display"
            } else {
                label.as_str()
            };
            format!(
                "Powerdive will share your request, screenshots of {area} including private windows, and visible foreground accessibility text with the selected model. It can move your mouse, click and type across apps for this request. Flagged actions pause for review. Your microphone stays off."
            )
        } else if demo {
            "Only the built-in sample and your request go to the offline planner. It follows a fixed script. Your windows and controls stay untouched.".to_owned()
        } else {
            let destination = match settings.provider {
                Provider::Fake => "the built-in offline planner. It follows a fixed script",
                Provider::Chatgpt => "ChatGPT through the signed-in Codex CLI. Your plan’s usage limits apply",
                p if p.uses_api_key() => "the selected online provider. Usage charges may apply",
                _ => "the selected server on this PC. Its configuration determines whether it forwards data",
            };
            let action = match mode {
                Mode::Background => {
                    "Background can click and type in this app. Only actions flagged for confirmation will ask first."
                }
                Mode::Guide => "Guide explains what to do. It sends no input.",
                Mode::Drive => {
                    "Drive can move your pointer, click and type while this app is in front. Only flagged actions ask for confirmation. Bring the app forward within 15 seconds of starting and after each approval. Switching away stops Drive."
                }
                _ => "Dry run sends no input.",
            };
            format!(
                "Powerdive shares screenshots of this app’s visible windows on one display, accessibility text and your request with {destination}. Screenshots can include sensitive information. {action}"
            )
        };
        if let Some(saved) = &routine {
            if mode == Mode::Guide
                || settings.provider == Provider::Fake
                || !matches!(&scope, Scope::Private(app) if Some(app.name.as_str()) == saved.plan["target"].as_str())
                || text != format!("Run {}", saved.name)
            {
                return Err("Choose the routine’s app and a real planner in Dry run, Background or Drive.".into());
            }
            disclosure.push_str(
                " If a saved step cannot be matched, the planner may take over to finish the original request.",
            );
        }
        if matches!(mode, Mode::Drive | Mode::Background) {
            disclosure.push_str(
                " The selected model may receive a fresh screenshot to check the result, including after saved steps.",
            );
        }
        if settings.privacy.notes {
            disclosure.push_str(" Notes for this app may be shared.");
        }
        if settings.privacy.memory {
            disclosure.push_str(" Your saved preferences may be shared.");
        }
        if settings.privacy.recent {
            disclosure.push_str(" Up to 12 recent requests across apps may be shared.");
        }
        if settings.privacy.history {
            disclosure.push_str(" This request and its status will be saved in local history.");
        }
        self.serial += 1;
        let review = Consent {
            id: self.serial,
            scope: label,
            mode,
            provider: settings.spec(),
            disclosure,
            text,
            demo,
            routine,
        };
        self.pending = Some(Pending {
            review: review.clone(),
            scope,
            settings,
            expires: Instant::now() + Duration::from_secs(120),
            drive_consent: display
                .filter(|_| typed_desktop)
                .map(desktop::DriveConsent::for_display),
            typed_desktop,
        });
        Ok(review)
    }

    // Each child still receives just one task. Start the restricted Codex
    // handshake during idle time without starting a capture session.
    pub fn prime(&mut self) {
        let Some(session) = self.listening.clone() else { return };
        if self.settings.provider != Provider::Chatgpt
            || self.settings.privacy.recent
            || self.settings.privacy.memory
            || session.load(Ordering::Acquire)
            || self.prepared.is_some()
        {
            return;
        }
        let settings = self.settings.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        if thread::Builder::new()
            .name("powerdive-warm".into())
            .spawn(move || {
                let _ = tx.send(Brain::start(&settings, None, session));
            })
            .is_ok()
        {
            self.prepared = Some(rx);
        }
    }

    pub fn end_listening(&mut self) {
        self.automatic = false;
        self.live_display = None;
        if let Some(session) = self.listening.take() {
            session.store(true, Ordering::Release);
        }
        self.prepared = None;
        self.stop();
    }

    // Only the microphone worker holds this identity. Typed desktop requests
    // use a separate immutable task review and require an explicit Drive start.
    #[cfg(test)]
    pub fn utterance(&mut self, session: &Arc<AtomicBool>, text: String) -> Result<u32, String> {
        self.spoken_task(session, text, None)
    }

    pub fn spoken_task(
        &mut self,
        session: &Arc<AtomicBool>,
        text: String,
        guide: Option<desktop::App>,
    ) -> Result<u32, String> {
        if !self.listening.as_ref().is_some_and(|id| Arc::ptr_eq(id, session))
            || session.load(Ordering::Acquire)
            || self.active.is_some()
            || self.settings.provider == Provider::Fake
            || text.trim().is_empty()
            || text.chars().count() > 4000
            || text.contains('\0')
        {
            return Err("Desktop voice session is unavailable.".into());
        }
        let display = match &self.live_display {
            Some((id, layout)) if *layout == powerdive_windows::win::capture::display_layout() => *id,
            Some(_) => return Err("Display layout changed. Restart listening.".into()),
            None => 1,
        };
        let label = desktop_label(display)?;
        self.serial += 1;
        self.pending = Some(Pending {
            review: Consent {
                id: self.serial,
                scope: guide.as_ref().map(|app| app.name.clone()).unwrap_or(label),
                provider: self.settings.spec(),
                mode: if guide.is_some() { Mode::Guide } else { Mode::Drive },
                text,
                disclosure: "Hands-free desktop session".into(),
                demo: false,
                routine: None,
            },
            scope: guide.map(Scope::Private).unwrap_or(Scope::FullScreen { display }),
            settings: self.settings.clone(),
            expires: Instant::now() + Duration::from_secs(5),
            drive_consent: None,
            typed_desktop: false,
        });
        Ok(self.serial)
    }

    pub fn pending_desktop(&self, id: u32) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| p.typed_desktop && p.review.id == id)
    }

    fn begin(&mut self, id: u32, drive: bool) -> Result<(Pending, Arc<AtomicBool>), String> {
        if self.active.is_some() || self.voice.is_some() || self.library_busy {
            return Err(BUSY.into());
        }
        let mut pending = self
            .pending
            .take()
            .filter(|p| p.review.id == id && p.expires > Instant::now())
            .ok_or(REVIEW_EXPIRED)?;
        match (&pending.scope, pending.review.mode, drive) {
            (Scope::FullScreen { display }, Mode::Drive, true)
                if pending.typed_desktop || self.listening.as_ref().is_some_and(|s| !s.load(Ordering::Acquire)) =>
            {
                if !pending.typed_desktop {
                    pending.drive_consent = Some(desktop::DriveConsent::for_display(*display));
                }
            }
            (Scope::Private(app), Mode::Drive, true) => {
                pending.drive_consent = Some(desktop::DriveConsent::for_app(app.clone()));
            }
            (_, Mode::Drive, _) | (_, _, true) => return Err("Review and explicitly allow Drive for this task.".into()),
            _ => {}
        }
        crate::speech::stop();
        let stop = Arc::new(AtomicBool::new(false));
        self.active = Some(Active {
            session: None,
            brain: None,
            accepted: false,
            stop_requested: None,
            stop: stop.clone(),
        });
        self.view = View {
            review: Some(pending.review.clone()),
            revision: self.view.revision + 1,
            active: true,
            status: "Starting the local brain".into(),
            ..View::default()
        };
        Ok((pending, stop))
    }

    pub fn confirm(&mut self, run: u32, id: String, approved: bool) -> Result<(), String> {
        if !self.view.review.as_ref().is_some_and(|r| r.id == run)
            || !self.view.confirmation.as_ref().is_some_and(|c| c.matches(&id))
        {
            return Err(APPROVAL_EXPIRED.into());
        }
        let session = self
            .active
            .as_ref()
            .and_then(|a| a.session.as_ref())
            .ok_or(APPROVAL_EXPIRED)?;
        session.confirm(id, approved)?;
        self.view.confirmation = None;
        self.view.revision += 1;
        Ok(())
    }

    pub fn drawings(&mut self, run: u32, paused: Option<bool>) -> Result<View, String> {
        let session = self
            .active
            .as_ref()
            .filter(|a| {
                !a.stop.load(Ordering::Acquire)
                    && self.view.sharing
                    && self
                        .view
                        .review
                        .as_ref()
                        .is_some_and(|r| r.id == run && r.mode != Mode::Drive)
            })
            .and_then(|a| a.session.as_ref())
            .ok_or("Drawing controls are unavailable for this task.")?;
        if let Some(paused) = paused {
            session.set_drawing_paused(paused)?;
            self.view.paused = paused;
        } else {
            session.clear_drawings()?;
        }
        self.view.revision += 1;
        Ok(self.snapshot())
    }

    pub fn stop(&mut self) {
        crate::speech::stop();
        self.pending = None;
        if let Some(voice) = &self.voice {
            voice.cancel();
        }
        if let Some(active) = &mut self.active {
            active.stop_requested.get_or_insert_with(Instant::now);
            active.stop.store(true, Ordering::Release);
            if let Some(session) = &active.session {
                session.stop();
            }
            self.view.confirmation = None;
            self.view.status = "Stopping".into();
            self.view.revision += 1;
        }
    }

    pub fn discard_review(&mut self, id: u32) {
        if self.pending.as_ref().is_some_and(|pending| pending.review.id == id) {
            self.pending = None;
        }
    }

    pub fn candidate(&self, run: u32) -> Result<Value, String> {
        self.view
            .candidate
            .clone()
            .filter(|_| {
                self.active.is_none()
                    && self.view.review.as_ref().is_some_and(|r| r.id == run)
                    && self.view.status == "Completed"
                    && self.view.failed == 0
            })
            .ok_or_else(|| "No eligible routine for this task.".to_owned())
    }

    pub fn clear(&mut self) -> Result<View, String> {
        self.idle()?;
        crate::speech::stop();
        self.view = View {
            revision: self.view.revision + 1,
            ..View::default()
        };
        Ok(self.snapshot())
    }
}

#[derive(Clone, Default)]
pub struct Controller(pub Arc<Mutex<State>>);

type Publish = Arc<dyn Fn(View) + Send + Sync>;

impl Controller {
    pub fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn start(&self, id: u32, drive: bool, publish: Publish) -> Result<View, String> {
        self.start_recorded(id, drive, publish, None)
    }

    pub fn start_recorded(&self, id: u32, drive: bool, publish: Publish, mut turn: Option<Turn>) -> Result<View, String> {
        let (request, stop) = self.lock().begin(id, drive).inspect_err(|_| {
            if let Some(turn) = &mut turn {
                turn.outcome("task setup failed");
            }
        })?;
        let owner = self.clone();
        let spawned = thread::Builder::new()
            .name("powerdive-supervisor".into())
            .spawn(move || {
                let began = Instant::now();
                let history = request.settings.privacy.history;
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| owner.run(request, &stop, &publish, turn.as_mut())))
                        .unwrap_or_else(|_| Err("The task worker stopped unexpectedly.".into()));
                let session = owner.lock().active.as_mut().and_then(|a| a.session.take());
                if let Some(session) = session {
                    session.stop();
                    owner.lock().view.performance.observation = session.metrics();
                    let _ = session.join();
                }
                let brain = {
                    let mut state = owner.lock();
                    state.view.performance.total_ms = began.elapsed().as_millis() as u64;
                    state.view.performance.stop_to_join_ms = state
                        .active
                        .as_ref()
                        .and_then(|a| a.stop_requested)
                        .map(|t| t.elapsed().as_millis() as u64);
                    state.active.as_mut().and_then(|a| a.brain.take())
                };
                drop(brain);
                if !matches!(result, Ok("Completed")) || stop.load(Ordering::Acquire) {
                    crate::speech::stop();
                }
                if let Some(turn) = &mut turn {
                    let failed = owner.lock().view.failed;
                    turn.outcome(if stop.load(Ordering::Acquire) || matches!(result, Ok("Stopped")) {
                        "stopped"
                    } else if result.is_err() {
                        "task failed or could not be verified"
                    } else if failed > 0 {
                        "planner ended with action failures"
                    } else {
                        "planner ended turn"
                    });
                }
                drop(turn);
                let (mut final_view, saving) = {
                    let mut state = owner.lock();
                    let save = history && state.active.as_ref().is_some_and(|a| a.accepted);
                    state.view.sharing = false;
                    state.view.confirmation = None;
                    state.view.revision += 1;
                    let mut view = state.snapshot();
                    view.active = false;
                    if stop.load(Ordering::Acquire) {
                        view.status = "Stopped".into();
                    } else {
                        match result {
                            Ok(status) => view.status = status.into(),
                            Err(reason) => {
                                view.status = "Couldn’t finish".into();
                                view.error = Some(reason.chars().take(500).collect());
                            }
                        }
                    }
                    let progress = save.then(|| {
                        state.view.status = "Saving history".into();
                        state.snapshot()
                    });
                    (view, progress)
                };
                // Sharing has already stopped. Keep the session slot until the
                // history write finishes so Clear cannot race a delayed insert.
                if let Some(progress) = saving
                    && let Some(review) = &final_view.review
                {
                    publish(progress);
                    let record = json!({
                        "text": review.text, "scope": review.scope, "mode": review.mode,
                        "provider": review.provider, "status": final_view.status,
                        "actions": final_view.actions, "failed": final_view.failed,
                        "demo": review.demo, "routine": review.routine.is_some(),
                    });
                    if let Err(reason) = library::record(record) {
                        final_view.warning = Some(reason);
                    }
                }
                {
                    let mut state = owner.lock();
                    state.active = None;
                    state.prime();
                    final_view.revision = state.view.revision + 1;
                    state.view = final_view.clone();
                }
                publish(final_view);
            });
        if spawned.is_err() {
            let mut state = self.lock();
            state.active = None;
            state.clear()?;
            return Err("Windows could not start the task worker.".into());
        }
        Ok(self.lock().snapshot())
    }

    fn run(&self, request: Pending, stop: &Arc<AtomicBool>, publish: &Publish, mut turn: Option<&mut Turn>) -> Result<&'static str, String> {
        let start = Instant::now();
        let prepared = self
            .lock()
            .prepared
            .take()
            .filter(|_| matches!(request.scope, Scope::FullScreen { .. }));
        let warm = prepared.is_some();
        let (brain, transport) = if let Some(rx) = prepared {
            loop {
                if stop.load(Ordering::Acquire) {
                    return Ok("Stopped");
                }
                match rx.recv_timeout(Duration::from_millis(25)) {
                    Ok(result) => {
                        let (brain, mut pipe) = result?;
                        pipe.attach(stop.clone());
                        break (brain, pipe);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(_) => return Err("The prepared planner disconnected.".into()),
                }
            }
        } else {
            Brain::start(&request.settings, request.review.routine.as_ref(), stop.clone())?
        };
        let (tx, rx) = mpsc::channel();
        let target_name = match &request.scope {
            Scope::Private(app) => Some(app.name.clone()),
            _ => None,
        };
        let overlays = target_name.is_some();
        let options = desktop::Options {
            overlays,
            companion: overlays && request.settings.companion,
            drive_consent: request.drive_consent,
        };
        let desktop_task = matches!(request.scope, Scope::FullScreen { .. });
        let config = Config {
            brain: String::new(),
            mode: request.review.mode,
            scope: request.scope,
        };
        let view = {
            let mut state = self.lock();
            if stop.load(Ordering::Acquire) {
                return Ok("Stopped");
            }
            state.view.performance.worker_ms = start.elapsed().as_millis() as u64;
            state.view.performance.warm = warm;
            let session = desktop::start_with_options(config, transport, options, move |e| {
                let _ = tx.send(e);
            })?;
            let active = state.active.as_mut().expect("worker owns active request");
            active.session = Some(session);
            active.brain = Some(brain);
            state.view.sharing = !request.review.demo;
            state.view.status = if request.review.mode == Mode::Drive && overlays {
                "Bring the selected app forward within 15 seconds"
            } else {
                "Preparing the first frame"
            }
            .into();
            state.view.revision += 1;
            state.snapshot()
        };
        publish(view);
        let deadline = Instant::now() + Duration::from_secs(150);
        let mut task = None;
        let mut guide_until = None;
        loop {
            if stop.load(Ordering::Acquire) {
                return Ok("Stopped");
            }
            if guide_until.is_some_and(|until| Instant::now() >= until) {
                return Ok("Completed");
            }
            if Instant::now() >= deadline {
                return Err("The request timed out. Try a smaller task.".into());
            }
            let event = match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(event) => event,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => return Err("The session disconnected unexpectedly.".into()),
            };
            let mut state = self.lock();
            if stop.load(Ordering::Acquire) {
                return Ok("Stopped");
            }
            match event {
                Event::Ready(created) => {
                    state.view.performance.ready_ms = start.elapsed().as_millis() as u64;
                    state.view.performance.session = Some(created.session.clone());
                    if created.provider.as_deref() != Some(&request.review.provider)
                        || created.decider.as_deref() != Some("local")
                    {
                        return Err("The brain reported an unexpected provider. The request was cancelled.".into());
                    }
                    state
                        .active
                        .as_ref()
                        .and_then(|a| a.session.as_ref())
                        .ok_or("Session ended.")?
                        .prompt(
                            if !request.review.demo
                                && request.review.routine.is_none()
                                && !request.settings.instructions.trim().is_empty()
                            {
                                let full = format!(
                                    "{}\nUser preferences (apply only when relevant to the current request): {}",
                                    request.review.text, request.settings.instructions
                                );
                                if full.chars().count() <= 4000 {
                                    full
                                } else {
                                    request.review.text.clone()
                                }
                            } else {
                                request.review.text.clone()
                            },
                        )?;
                    state.view.status = "Request sent".into();
                }
                Event::Task(t) if t.state == "active" && t.origin.as_deref() == Some("user") && task.is_none() => {
                    task = Some(t.task_id);
                    state.active.as_mut().expect("active session").accepted = true;
                    state.view.status = "Working".into();
                }
                Event::Task(t) if task.as_ref() == Some(&t.task_id) => match t.state.as_str() {
                    "done" if request.review.mode == Mode::Guide => {
                        guide_until.get_or_insert(Instant::now() + Duration::from_secs(8));
                        state.view.status = "Guide complete · marks will close shortly".into();
                    }
                    "done" => {
                        if t.origin.as_deref() == Some("user")
                            && request.review.routine.is_none()
                            && !request.review.demo
                            && request.settings.provider != Provider::Fake
                            && state.view.failed == 0
                        {
                            state.view.candidate = t.routine.filter(|plan| {
                                plan["target"].as_str() == target_name.as_deref()
                                    && plan["request"].as_str() == Some(&request.review.text)
                            });
                        }
                        return Ok("Completed");
                    }
                    "stopped" => return Ok("Stopped"),
                    _ => continue,
                },
                Event::Task(_) => continue,
                Event::Label(label) if label.label != "Listening" => state.view.status = label.label,
                Event::Label(_) => continue,
                Event::Say(say) => {
                    if let Some(turn) = turn.as_deref_mut() {
                        turn.step("assistant reply", "received");
                    }
                    crate::speech::reply(&say.text);
                    if state.view.replies.len() >= 50 {
                        state.view.replies.remove(0);
                    }
                    state.view.replies.push(say.text.chars().take(8000).collect());
                }
                Event::Draw(_) => {
                    if let Some(turn) = turn.as_deref_mut() {
                        turn.step("draw", "instruction received");
                    }
                    continue; // The native worker renders ink.
                }
                Event::Confirm(c) => {
                    if let Some(turn) = turn.as_deref_mut() {
                        turn.step("confirmation", "requested");
                    }
                    if !matches!(request.review.mode, Mode::Background | Mode::Drive) {
                        state
                            .active
                            .as_ref()
                            .and_then(|a| a.session.as_ref())
                            .ok_or("Session ended.")?
                            .confirm(c.confirm_id, false)?;
                    } else if state.automatic
                        && desktop_task
                        && request.review.mode == Mode::Drive
                        && state.listening.as_ref().is_some_and(|s| !s.load(Ordering::Acquire))
                        && !stop.load(Ordering::Acquire)
                    {
                        let confirmation = Confirmation::new(c)?;
                        state
                            .active
                            .as_ref()
                            .and_then(|a| a.session.as_ref())
                            .ok_or("Session ended.")?
                            .confirm(confirmation.id, false)?;
                        return Err("Unattended task stopped at an action requiring approval. Review the result before continuing.".into());
                    } else {
                        state.view.confirmation = Some(Confirmation::new(c)?);
                    }
                }
                Event::ConfirmClosed { confirm_id } => {
                    if let Some(turn) = turn.as_deref_mut() {
                        turn.step("confirmation", "closed");
                    }
                    if state.view.confirmation.as_ref().is_some_and(|c| c.id == confirm_id) {
                        state.view.confirmation = None;
                    }
                }
                Event::Result { ok, action, observation, .. } => {
                    if let Some(turn) = turn.as_deref_mut() {
                        turn.step(action, observation);
                    }
                    state
                        .view
                        .performance
                        .first_result_ms
                        .get_or_insert_with(|| start.elapsed().as_millis() as u64);
                    state.view.actions += 1;
                    if !ok {
                        state.view.failed += 1;
                    }
                }
                Event::Error(reason) => return Err(reason),
                Event::Stopped => return Ok("Stopped"),
            }
            state.view.revision += 1;
            let view = state.snapshot();
            drop(state);
            publish(view);
        }
    }
}

#[cfg(test)]
mod tests;
