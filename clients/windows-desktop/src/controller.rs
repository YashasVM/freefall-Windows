//! One authorization, one managed brain, one immutable scope, one request.
use crate::{
    brain::Brain,
    library::{self, Routine},
    settings::{Provider, Settings},
};
use freefall_client_core::protocol::ConfirmRequest;
use freefall_windows::desktop::{self, App, Config, Event, Mode, Scope, Session};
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

struct Pending {
    review: Consent,
    scope: Scope,
    settings: Settings,
    expires: Instant,
    drive_consent: Option<desktop::DriveConsent>,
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
pub struct View {
    pub revision: u32,
    pub active: bool,
    pub sharing: bool,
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
}

#[derive(Default)]
pub struct State {
    pub library_busy: bool,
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
        if let Some(c) = &mut view.confirmation {
            c.remaining_ms = c.expires.saturating_duration_since(Instant::now()).as_millis() as u64;
        }
        view
    }

    pub fn idle(&mut self) -> Result<(), String> {
        if self.active.is_some() || self.voice.is_some() || self.library_busy {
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
        let (scope, label) = if demo {
            (Scope::Demo, "Sample workspace".to_owned())
        } else {
            let (_, app) = self
                .apps
                .iter()
                .find(|(choice, _)| choice.id == target)
                .ok_or("Choose a visible app. Refresh if it has been restarted.")?;
            (Scope::Private(app.clone()), format!("{} · PID {}", app.name, app.pid))
        };
        let mut disclosure = if demo {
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
                "Freefall shares screenshots of this app’s visible windows on one display, accessibility text and your request with {destination}. Screenshots can include sensitive information. {action}"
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
            drive_consent: None,
        });
        Ok(review)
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
        if let Some(active) = &self.active {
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
        let (request, stop) = self.lock().begin(id, drive)?;
        let owner = self.clone();
        let spawned = thread::Builder::new()
            .name("freefall-supervisor".into())
            .spawn(move || {
                let history = request.settings.privacy.history;
                let result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| owner.run(request, &stop, &publish)))
                        .unwrap_or_else(|_| Err("The task worker stopped unexpectedly.".into()));
                let session = owner.lock().active.as_mut().and_then(|a| a.session.take());
                if let Some(session) = session {
                    session.stop();
                    let _ = session.join();
                }
                let brain = owner.lock().active.as_mut().and_then(|a| a.brain.take());
                drop(brain);
                if !matches!(result, Ok("Completed")) || stop.load(Ordering::Acquire) {
                    crate::speech::stop();
                }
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

    fn run(&self, request: Pending, stop: &Arc<AtomicBool>, publish: &Publish) -> Result<&'static str, String> {
        let (brain, transport) = Brain::start(&request.settings, request.review.routine.as_ref(), stop.clone())?;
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
            let session = desktop::start_with_options(config, transport, options, move |e| {
                let _ = tx.send(e);
            })?;
            let active = state.active.as_mut().expect("worker owns active request");
            active.session = Some(session);
            active.brain = Some(brain);
            state.view.sharing = !request.review.demo;
            state.view.status = if request.review.mode == Mode::Drive {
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
                        .prompt(request.review.text.clone())?;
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
                    crate::speech::reply(&say.text);
                    if state.view.replies.len() >= 50 {
                        state.view.replies.remove(0);
                    }
                    state.view.replies.push(say.text.chars().take(8000).collect());
                }
                Event::Draw(_) => continue, // The native worker renders ink.
                Event::Confirm(c) => {
                    if !matches!(request.review.mode, Mode::Background | Mode::Drive) {
                        state
                            .active
                            .as_ref()
                            .and_then(|a| a.session.as_ref())
                            .ok_or("Session ended.")?
                            .confirm(c.confirm_id, false)?;
                    } else {
                        state.view.confirmation = Some(Confirmation::new(c)?);
                    }
                }
                Event::ConfirmClosed { confirm_id } => {
                    if state.view.confirmation.as_ref().is_some_and(|c| c.id == confirm_id) {
                        state.view.confirmation = None;
                    }
                }
                Event::Result { ok, .. } => {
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
