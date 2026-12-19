//! One client session with the brain: send frames and element tables, run the
//! brain's commands through the mode gate, answer confirmations and queries.
//!
//! Defaults are the safe ones: dry-run mode (plan, post nothing), full-screen
//! capture unless the user picks Private mode, confirmations denied by a
//! client without UI, Esc twice stops everything.

use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::backend::{AxAction, Backends, Foreground};
use crate::draw::{Drawing, Overlay, Placement, Spec};
use crate::lines::{self, Line};
use crate::media::{self, MediaKind};
use crate::plan::{self, Mapping};
use crate::privacy::{self, CapturePlan, CaptureScope, FrameGuard, TargetBinding};
use crate::protocol::*;
use crate::safety::{self, ConfirmPolicy, Decision, InputArbiter, StopToken, UserEvent};
use crate::transport::{Incoming, Transport};

#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// `client` in session.create, e.g. "powerdive-windows/0.1".
    pub client_name: String,
    pub mode: Mode,
    pub scope: CaptureScope,
    pub drive_consent: bool,
    pub confirm: ConfirmPolicy,
    /// `platform` in session.create (macos, windows, linux): the brain plans
    /// ctrl shortcuts on Windows and Linux. From the client name by default.
    pub platform: Option<String>,
}

impl ClientConfig {
    pub fn new(client_name: &str) -> Self {
        ClientConfig {
            client_name: client_name.to_string(),
            mode: Mode::DryRun,
            scope: CaptureScope::FullScreen { display: 1 },
            drive_consent: false,
            confirm: ConfirmPolicy::Deny,
            platform: platform_of(client_name).map(str::to_string),
        }
    }
}

/// Drains the user's input since the last call (the OS monitor).
pub type UserMonitor = Box<dyn FnMut() -> Vec<UserEvent>>;

const KEEP_FRAMES: usize = 16;
const KEEP_TABLES: usize = 8;

struct Pending {
    request: ConfirmRequest,
    deadline: Instant,
    session: String,
    mode: Mode,
    scope: CaptureScope,
}

#[derive(Debug, Default, Copy, Clone, Serialize)]
pub struct CaptureMetrics {
    pub frames: u32,
    pub capture_us: u64,
    pub encode_us: u64,
    pub accessibility_us: u64,
    pub jpeg_bytes: u64,
}

pub struct Client<T: Transport> {
    pub cfg: ClientConfig,
    t: T,
    b: Backends,
    started: Instant,
    ids: u64,
    pub session: Option<String>,
    pub metrics: CaptureMetrics,
    seq: u32,
    frames: VecDeque<(u32, Mapping)>,
    last_plan: Option<CapturePlan>,
    guard: FrameGuard,
    tables: VecDeque<(String, Vec<AxElement>)>,
    last_table: Option<(Vec<AxElement>, [u32; 2])>,
    desktop: Option<Foreground>,
    desktop_read: Option<Instant>,
    desktop_since: u32,
    table_serial: u32,
    arbiter: InputArbiter,
    /// Commands not finished yet, the running one first.
    queue: VecDeque<WireCommand>,
    /// When the `wait` at the front of the queue is over.
    wake: Option<Instant>,
    /// Results not sent yet.
    finished: Vec<CommandResult>,
    stop: StopToken,
    interrupted: Option<Decision>,
    pending: Option<Pending>,
    seen_requests: HashSet<String>,
    guarded_commands: HashSet<String>,
    approved_commands: std::collections::HashMap<String, Pending>,
    active_task: Option<Value>,
    /// None for protocol clients accepting externally started tasks.
    local_prompt: Option<bool>,
    /// The OS user-input monitor (low-level hooks on Windows), polled between
    /// brain messages and before every command, so takeover and Esc twice
    /// fire while a batch runs.
    monitor: Option<UserMonitor>,
    overlay: Option<Box<dyn Overlay>>,
    draw_paused: bool,
    next_layout_check: Instant,
    /// Local-only notes (never sent to the brain or a model).
    pub log: Vec<String>,
    pub said: Vec<String>,
    pub labels: Vec<String>,
    pub results: Vec<CommandResult>,
}

impl<T: Transport> Client<T> {
    pub fn new(cfg: ClientConfig, t: T, b: Backends) -> Self {
        let guard = FrameGuard::new(&cfg.scope);
        Client {
            cfg,
            t,
            b,
            started: Instant::now(),
            ids: 0,
            session: None,
            metrics: CaptureMetrics::default(),
            seq: 0,
            frames: VecDeque::new(),
            last_plan: None,
            guard,
            tables: VecDeque::new(),
            last_table: None,
            desktop: None,
            desktop_read: None,
            desktop_since: 0,
            table_serial: 0,
            arbiter: InputArbiter::new(),
            queue: VecDeque::new(),
            wake: None,
            finished: Vec::new(),
            stop: StopToken::default(),
            interrupted: None,
            pending: None,
            seen_requests: HashSet::new(),
            guarded_commands: HashSet::new(),
            approved_commands: Default::default(),
            active_task: None,
            local_prompt: None,
            monitor: None,
            overlay: None,
            draw_paused: false,
            next_layout_check: Instant::now(),
            log: Vec::new(),
            said: Vec::new(),
            labels: Vec::new(),
            results: Vec::new(),
        }
    }

    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn stopped(&self) -> bool {
        self.stop.stopped()
    }

    pub fn with_stop_token(mut self, stop: StopToken) -> Self {
        self.stop = stop;
        self
    }

    /// Restrict a managed desktop session to tasks requested from its own UI.
    pub fn require_local_prompt(mut self) -> Self {
        self.local_prompt = Some(false);
        self
    }

    pub fn stop(&mut self) -> Result<(), String> {
        self.stop.stop();
        let result = self.end_task();
        self.overlay = None;
        result
    }

    pub fn with_overlay(mut self, overlay: Box<dyn Overlay>) -> Result<Self, String> {
        if self.session.is_some() || self.binding().is_none() {
            return Err("a drawing overlay requires a new private session".into());
        }
        self.overlay = Some(overlay);
        Ok(self)
    }

    pub fn clear_drawings(&mut self) -> Result<(), String> {
        self.overlay.as_mut().ok_or("drawing is disabled")?.clear_user()?;
        self.draw_feedback()
    }

    pub fn set_drawing_paused(&mut self, paused: bool) -> Result<(), String> {
        if self.draw_paused == paused {
            return Ok(());
        }
        if paused {
            self.clear_drawings()?;
        }
        self.draw_paused = paused;
        let kind = if paused { "paused" } else { "resumed" };
        self.send(ev::DRAW_EVENT, &json!({"kind":kind,"by":"user"}))
    }

    fn end_task(&mut self) -> Result<(), String> {
        self.queue.clear();
        self.approved_commands.clear();
        self.wake = None;
        if self.active_task.take().is_some() && self.local_prompt.is_some() {
            self.local_prompt = Some(false);
        }
        self.release_input();
        self.deny_pending()
    }

    fn send(&mut self, kind: &str, data: &impl Serialize) -> Result<(), String> {
        self.ids += 1;
        let text = encode(kind, self.session.as_deref(), self.now(), self.ids, data);
        self.t.send_text(text)
    }

    fn binding(&self) -> Option<TargetBinding> {
        self.cfg.scope.binding()
    }

    /// Send `session.create` and wait for `session.created`.
    pub fn start(&mut self, timeout: Duration) -> Result<SessionCreated, String> {
        let mut modes = vec![Mode::DryRun];
        if self.cfg.mode != Mode::DryRun {
            modes.push(self.cfg.mode);
        }
        let target_app = match &self.cfg.scope {
            CaptureScope::Private { name, .. } => Some(name.clone()),
            CaptureScope::FullScreen { .. } => None,
        };
        let mut capabilities = vec![CAPABILITIES[0].to_string()];
        if target_app.is_some() || self.desktop_ax() {
            capabilities.push(CAPABILITIES[1].to_string());
            if target_app.is_some() && self.overlay.is_some() {
                capabilities.push(CAPABILITIES[2].to_string());
            }
        }
        // The brain uses the first display until the frame metadata arrives.
        let mut displays = self.b.capture.displays();
        if self.cfg.platform.as_deref() == Some("windows")
            && let Some(index) = displays.iter().position(|d| d.id == self.cfg.scope.display())
        {
            displays[..=index].rotate_right(1);
        }
        let create = SessionCreate {
            client: self.cfg.client_name.clone(),
            displays,
            modes,
            mode: self.cfg.mode,
            input_backend: if self.cfg.mode.posts_nothing() {
                "dry-run".into()
            } else {
                self.b.input.name().into()
            },
            target_app,
            capabilities,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            platform: self.cfg.platform.clone(),
        };
        self.send(ev::SESSION_CREATE, &create)?;
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.stop.check()?;
            let left = deadline.saturating_duration_since(Instant::now());
            if let Some(BrainEvent::SessionCreated(c)) = self.pump(left.min(Duration::from_millis(50)))? {
                return Ok(c);
            }
        }
        Err("no session.created from the brain".into())
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.stop.check()?;
        self.deny_pending()?;
        self.approved_commands.clear();
        self.send(ev::INPUT_TEXT_APPEND, &json!({ "text": text }))?;
        if self.local_prompt.is_some() {
            self.local_prompt = Some(true);
        }
        Ok(())
    }

    pub fn pending_confirmation(&self) -> Option<&ConfirmRequest> {
        self.pending.as_ref().map(|p| &p.request)
    }

    fn reply(&mut self, confirm_id: String, approved: bool) -> Result<(), String> {
        self.send(ev::CONFIRM_REPLY, &ConfirmReply { confirm_id, approved })
    }

    fn deny_pending(&mut self) -> Result<(), String> {
        if let Some(p) = self.pending.take() {
            self.reply(p.request.confirm_id, false)?;
        }
        Ok(())
    }

    fn request_confirmation(&mut self, request: &ConfirmRequest) -> Result<(), String> {
        if self.cfg.mode == Mode::Drive && !self.b.input.held().is_empty() {
            self.release_input();
            if !self.b.input.held().is_empty() {
                return Err("cannot show a confirmation while input is held".into());
            }
        }
        let id = &request.confirm_id;
        let Some(session) = self.session.clone() else {
            return Err("confirmation before session creation".into());
        };
        let new_command = if let Some(cmd) = &request.cmd_id {
            if cmd.trim().is_empty() || cmd.len() > 256 || self.guarded_commands.len() >= 4096 {
                return Err("invalid confirmation command id or session limit exceeded".into());
            }
            self.approved_commands.remove(cmd);
            self.guarded_commands.insert(cmd.clone())
        } else {
            true
        };
        let new_id = !id.trim().is_empty()
            && id.len() <= 256
            && self.seen_requests.len() < 4096
            && self.seen_requests.insert(id.clone());
        // A duplicate cannot open a second dialog or reuse an earlier answer.
        // A conflicting request is ambiguous. Deny both rather than replace one.
        if let Some(p) = &self.pending {
            let duplicate = p.request.confirm_id == *id;
            self.deny_pending()?;
            if !duplicate {
                self.reply(id.clone(), false)?;
            }
            return Ok(());
        }
        if self.cfg.confirm != ConfirmPolicy::Prompt
            || self.stopped()
            || !new_id
            || !new_command
            || request.summary.trim().is_empty()
            || request.summary.chars().count() > 4096
            || !request.countdown_s.is_finite()
            || request.countdown_s <= 0.0
        {
            return self.reply(id.clone(), false);
        }
        let mut request = request.clone();
        request.countdown_s = request.countdown_s.min(60.0);
        self.pending = Some(Pending {
            deadline: Instant::now() + Duration::from_secs_f64(request.countdown_s),
            request,
            session,
            mode: self.cfg.mode,
            scope: self.cfg.scope.clone(),
        });
        Ok(())
    }

    /// True if a live request matched. A mismatch leaves the actual request
    /// pending. A stale request is always answered with a denial.
    pub fn confirm(&mut self, id: &str, approved: bool) -> Result<bool, String> {
        let Some(p) = self.pending.as_ref().filter(|p| p.request.confirm_id == id) else {
            return Ok(false);
        };
        let valid = self.live_request(p);
        let pending = self.pending.take();
        self.reply(id.to_string(), approved && valid)?;
        if approved
            && valid
            && let Some(p) = pending
            && let Some(cmd) = p.request.cmd_id.clone()
        {
            self.approved_commands.insert(cmd, p);
        }
        Ok(valid)
    }

    fn live_request(&self, p: &Pending) -> bool {
        self.cfg.confirm == ConfirmPolicy::Prompt
            && self.cfg.mode == p.mode
            && self.cfg.scope == p.scope
            && self.session.as_ref() == Some(&p.session)
            && self.guard.tripped().is_none()
            && self.b.capture.validate_layout().is_ok()
            && self
                .binding()
                .is_none_or(|t| self.b.probe.start_time(t.pid) == Some(t.start_time))
            && !self.stopped()
            && Instant::now() < p.deadline
    }

    fn invalidate_observations(&mut self) {
        self.frames.clear();
        self.last_plan = None;
        self.desktop = None;
        self.desktop_read = None;
        self.tables.clear();
        self.last_table = None;
    }

    /// Capture and send one frame if the scope allows it, then the target's
    /// element table (Private mode). Returns whether a frame was sent.
    pub fn capture_once(&mut self) -> Result<bool, String> {
        if self.stopped() || self.guard.tripped().is_some() {
            return Ok(false);
        }
        self.b.capture.validate_layout()?;
        let display = self.cfg.scope.display();
        let bounds = self.b.capture.display_bounds(display).ok_or("unknown display")?;
        let windows = self.b.capture.windows();
        let plan = match privacy::plan_capture(&self.cfg.scope, bounds, &windows) {
            Ok(p) => p,
            Err(why) => {
                self.invalidate_observations();
                self.release_input();
                self.log.push(format!("no frame: {why:?}"));
                return Ok(false);
            }
        };
        // Commands run in this same loop, so every input acknowledged so far
        // was posted before this instant and none during the grab.
        let front = self.desktop_ax().then(|| self.b.ax.foreground(plan.region)).flatten();
        let captured = self.now();
        let began = Instant::now();
        let frame = self.b.capture.grab(display, &plan)?;
        self.metrics.frames += 1;
        self.metrics.jpeg_bytes += frame.jpeg.len() as u64;
        let encode = self.b.capture.last_encode_us();
        self.metrics.encode_us += encode;
        self.metrics.capture_us += (began.elapsed().as_micros() as u64).saturating_sub(encode);
        self.stop.check()?;
        if !self.guard.allow(frame.owner, self.b.probe.as_ref()) {
            self.invalidate_observations();
            self.release_input();
            self.log
                .push(format!("capture stopped: {}", self.guard.tripped().unwrap_or("guard")));
            return Ok(false);
        }
        self.seq += 1;
        let seq = self.seq;
        let size = [frame.width, frame.height];
        self.t
            .send_binary(media::encode(MediaKind::ScreenFrame, self.now(), seq, &frame.jpeg))?;
        let private = plan.keep.is_some();
        let meta = FrameMeta {
            seq,
            width: frame.width,
            height: frame.height,
            display,
            scale: frame.width as f64 / plan.region[2],
            changed_rect: None,
            region: private.then_some(plan.region),
            windows: plan.windows,
            captured: Some(captured),
        };
        self.send(ev::FRAME_META, &meta)?;
        if self.last_plan.as_ref() != Some(&plan) || self.frames.back().is_some_and(|(_, m)| m.frame != size) {
            self.invalidate_observations();
        }
        self.last_plan = Some(plan.clone());
        self.frames.push_back((
            seq,
            Mapping {
                region: plan.region,
                frame: size,
            },
        ));
        while self.frames.len() > KEEP_FRAMES {
            self.frames.pop_front();
        }
        let ax_start = Instant::now();
        if let Some(target) = self.binding() {
            let tree = self.b.ax.tree(target, plan.region, size)?;
            self.stop.check()?;
            let (elements, truncated) = privacy::element_table(&tree, target, size);
            self.publish_table(seq, size, elements, truncated)?;
        } else if self.desktop_ax() {
            self.observe_desktop(front, seq, plan.region, size)?;
        }
        self.metrics.accessibility_us += ax_start.elapsed().as_micros() as u64;
        Ok(true)
    }

    fn desktop_ax(&self) -> bool {
        self.binding().is_none()
            && self.cfg.mode == Mode::Drive
            && self.cfg.drive_consent
            && self.b.ax.supports_foreground()
    }

    fn observe_desktop(
        &mut self,
        front: Option<Foreground>,
        seq: u32,
        region: [f64; 4],
        size: [u32; 2],
    ) -> Result<(), String> {
        let mut scope = front.filter(|f| self.b.ax.foreground(region) == Some(*f));
        if scope.is_some()
            && scope == self.desktop
            && self
                .desktop_read
                .is_some_and(|t| t.elapsed() < Duration::from_millis(200))
            && let Some((elements, _)) = &self.last_table
        {
            return self.publish_table(seq, size, elements.clone(), false);
        }
        let mut result = (Vec::new(), false);
        if let Some(f) = scope {
            let tree = self.b.ax.foreground_tree(f, region, size);
            self.stop.check()?;
            if let Ok(tree) = tree
                && self.b.ax.foreground(region) == Some(f)
            {
                result = privacy::element_table(&tree, f.owner, size);
            } else {
                scope = None;
            }
        }
        if self.desktop != scope {
            self.tables.clear();
            self.last_table = None;
        }
        self.desktop = scope;
        self.desktop_read = Some(Instant::now());
        self.publish_table(seq, size, result.0, result.1)
    }

    fn publish_table(
        &mut self,
        seq: u32,
        size: [u32; 2],
        elements: Vec<AxElement>,
        truncated: bool,
    ) -> Result<(), String> {
        if self
            .last_table
            .as_ref()
            .is_some_and(|(previous, frame)| previous == &elements && *frame == size)
            && let Some((table, _)) = self.tables.back()
        {
            let table = table.clone();
            return self.send(
                ev::AX_ELEMENTS,
                &AxElements {
                    table,
                    frame_seq: seq,
                    frame: size,
                    elements: None,
                    truncated: None,
                    unchanged: Some(true),
                },
            );
        }
        if self.desktop.is_some() {
            self.desktop_since = seq;
            self.tables.clear();
        }
        self.table_serial += 1;
        let table = format!("t{}", self.table_serial);
        self.tables.push_back((table.clone(), elements.clone()));
        while self.tables.len() > KEEP_TABLES {
            self.tables.pop_front();
        }
        self.last_table = Some((elements.clone(), size));
        self.send(
            ev::AX_ELEMENTS,
            &AxElements {
                table,
                frame_seq: seq,
                frame: size,
                elements: Some(elements),
                truncated: truncated.then_some(true),
                unchanged: None,
            },
        )
    }

    /// Receive and handle at most one message, and carry on after a `wait`
    /// that is over. Returns early when a `wait` ends before `timeout`.
    pub fn pump(&mut self, timeout: Duration) -> Result<Option<BrainEvent>, String> {
        self.draw_feedback()?;
        let left = |t: Instant| t.saturating_duration_since(Instant::now());
        let timeout = self.wake.map_or(timeout, |t| timeout.min(left(t)));
        let timeout = self.pending.as_ref().map_or(timeout, |p| timeout.min(left(p.deadline)));
        let incoming = self.t.recv(timeout)?;
        if self
            .pending
            .as_ref()
            .is_some_and(|p| self.stopped() || Instant::now() >= p.deadline)
        {
            self.deny_pending()?;
        }
        let text = match incoming {
            // Only when nothing has arrived: a stop already sent comes first.
            None => return self.run_queue().map(|_| None),
            Some(Incoming::Binary(_)) => return Ok(None), // agent voice: not in this skeleton
            Some(Incoming::Closed) => return Err("brain closed the session".into()),
            Some(Incoming::Text(t)) => t,
        };
        let (session, event) = BrainEvent::decode(&text)?;
        match (&self.session, &event) {
            (None, BrainEvent::SessionCreated(c)) if !c.session.is_empty() && session.as_ref() == Some(&c.session) => {}
            (None, BrainEvent::Error(e)) => return Err(format!("brain: {}", e.code)),
            (None, _) | (Some(_), BrainEvent::SessionCreated(_)) => return Err("invalid session handshake".into()),
            (Some(_), _) if session != self.session => return Err("brain event belongs to another session".into()),
            _ => {}
        }
        self.handle(&event)?;
        Ok(Some(event))
    }

    fn handle(&mut self, event: &BrainEvent) -> Result<(), String> {
        if self.local_prompt == Some(false)
            && matches!(
                event,
                BrainEvent::Commands(_) | BrainEvent::ConfirmRequest(_) | BrainEvent::AxQuery(_) | BrainEvent::Draw(_)
            )
        {
            return Err("unsolicited action outside a desktop request".into());
        }
        match event {
            BrainEvent::SessionCreated(c) => self.session = Some(c.session.clone()),
            BrainEvent::Label(l) => {
                if matches!(l.label.as_str(), "Paused" | "Listening") {
                    // The task ended. As on macOS, what is left never runs and
                    // nothing stays held; the brain forgets its holds here too.
                    self.end_task()?;
                }
                self.labels.push(l.label.clone());
            }
            BrainEvent::Say(s) => self.said.push(s.text.clone()),
            BrainEvent::Error(e) => {
                self.end_task()?;
                if self.local_prompt.is_some() {
                    self.local_prompt = Some(false);
                }
                self.log.push(format!("brain error {}: {}", e.code, e.message));
            }
            BrainEvent::Commands(c) => {
                self.queue.extend(c.cmds.iter().cloned());
                self.run_queue()?;
            }
            BrainEvent::ConfirmRequest(r) => self.request_confirmation(r)?,
            BrainEvent::AxQuery(q) => {
                // Only the bound target's elements; without one, nothing (no other app is read).
                let (elements, frame) = match (self.binding(), self.frames.back().map(|(_, m)| *m)) {
                    (Some(target), Some(m)) if !self.stopped() && self.guard.tripped().is_none() => {
                        let tree = self.b.ax.tree(target, m.region, m.frame)?;
                        self.stop.check()?;
                        (privacy::element_table(&tree, target, m.frame).0, Some(m.frame))
                    }
                    _ => (Vec::new(), None),
                };
                let app = match &self.cfg.scope {
                    CaptureScope::Private { name, .. } => Some(name.clone()),
                    CaptureScope::FullScreen { .. } => None,
                };
                self.send(
                    ev::AX_RESULT,
                    &AxResult {
                        query_id: q.query_id.clone(),
                        app,
                        elements,
                        frame,
                    },
                )?;
            }
            BrainEvent::TaskUpdated(t) if t.state == "active" => {
                if self.active_task.as_ref().is_some_and(|id| *id != t.task_id) {
                    self.end_task()?;
                }
                self.active_task = Some(t.task_id.clone());
            }
            BrainEvent::TaskUpdated(t)
                if matches!(t.state.as_str(), "done" | "stopped")
                    && self.active_task.as_ref().is_none_or(|id| *id == t.task_id) =>
            {
                self.end_task()?
            }
            BrainEvent::Draw(ink) if self.overlay.is_some() => {
                // Legacy ink has no command id to acknowledge. Never retry it
                // on another display or with stale coordinates.
                let spec = Spec::ink(ink)?;
                let seq = self.frames.back().map(|f| f.0);
                if let Err(e) = self.draw(spec, seq, None) {
                    self.log.push(format!("ink skipped: {e}"));
                }
            }
            BrainEvent::Safety(s)
                if self.overlay.is_some() && !self.draw_paused && self.local_prompt != Some(false) =>
            {
                if s.withdrawn || s.outcome.as_deref() == Some("block") {
                    self.overlay.as_mut().unwrap().preview(&s.cmd_id, None);
                } else if let Some(target) = s.target
                    && target.display.is_none_or(|id| id == self.cfg.scope.display())
                    && let Ok(m) = self.mapping(s.frame_seq)
                    && let Ok((x, y)) = m.to_global(target.x.floor() as i64, target.y.floor() as i64)
                    && self.validate_crop().is_ok()
                {
                    self.overlay.as_mut().unwrap().preview(&s.cmd_id, Some([x, y]));
                }
            }
            BrainEvent::TaskUpdated(_) | BrainEvent::Draw(_) | BrainEvent::Other(_) | BrainEvent::Safety(_) => {}
        }
        Ok(())
    }

    /// Run queued commands up to a `wait` that is not over, and send their
    /// results. It never sleeps: frames, queries and stop go on meanwhile.
    fn run_queue(&mut self) -> Result<(), String> {
        while let Some(c) = self.queue.front().cloned() {
            // The user moves first: a takeover or Esc twice since the last
            // command NACKs the rest, which then never run.
            if self.poll_user()? != Decision::Ignore {
                break;
            }
            if let Ok(Line::Wait { ms }) = lines::parse(&c.line)
                && !self.stopped()
            {
                let now = Instant::now();
                if now < *self.wake.get_or_insert(now + Duration::from_millis(ms)) {
                    break;
                }
                self.wake = None;
            }
            let result = self.execute(&c);
            if let Some(d) = self.interrupted.take() {
                self.interrupt(d)?;
                break;
            }
            self.finished.push(result);
            self.queue.pop_front();
        }
        self.send_results()
    }

    fn send_results(&mut self) -> Result<(), String> {
        if self.finished.is_empty() {
            return Ok(());
        }
        let results = std::mem::take(&mut self.finished);
        self.results.extend(results.iter().cloned());
        self.send(ev::COMMAND_RESULTS, &CommandResults { results })
    }

    fn execute(&mut self, c: &WireCommand) -> CommandResult {
        let outcome = self.run(c);
        // A raw click or key can change the foreground tree just as an
        // element action can. Never relabel the pre-action cache as evidence.
        self.desktop_read = None;
        if outcome.is_err() && !self.b.input.held().is_empty() {
            self.release_input();
        }
        let at = self.now();
        match outcome {
            Ok(observed) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: true,
                at,
                error: None,
                observed: Some(observed),
            },
            Err(error) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: false,
                at,
                error: Some(error),
                observed: None,
            },
        }
    }

    fn run(&mut self, c: &WireCommand) -> Result<Value, String> {
        if self.stopped() {
            return Err("bad_command: stopped by the user".into());
        }
        if self.pending.is_some() {
            return Err("bad_command: confirmation pending".into());
        }
        if self.guarded_commands.contains(&c.cmd_id)
            && !self
                .approved_commands
                .remove(&c.cmd_id)
                .is_some_and(|p| p.request.cmd_id.as_ref() == Some(&c.cmd_id) && self.live_request(&p))
        {
            return Err("bad_command: missing or expired approval".into());
        }
        let line = lines::parse(&c.line).map_err(|e| format!("bad_command: {e}"))?;
        if let Line::Draw(spec) = line {
            if c.mode.is_some_and(|m| m != self.cfg.mode) {
                return Err("bad_command: drawing mode mismatch".into());
            }
            return self.draw(spec, c.frame_seq.or(c.seq), c.element.as_ref());
        }
        if !line.posts_input() {
            return Ok(json!({ "via": "noop" }));
        }
        let target = self.binding();
        safety::check_mode(self.cfg.mode, c.mode, self.cfg.drive_consent, target.is_some())?;
        self.b.capture.validate_layout()?;
        if self.guard.tripped().is_some()
            || target.is_some_and(|t| self.b.probe.start_time(t.pid) != Some(t.start_time))
        {
            return Err("stale_target".into());
        }
        if line.is_element() {
            return self.run_element(c, &line);
        }
        if matches!(&line, Line::Release { key } if key == "all") {
            if self.cfg.mode == Mode::DryRun {
                return Ok(json!({ "via": "dry-run", "planned": ["release all"] }));
            }
            // The brain's own `release all` ends a drag where the pointer is.
            let released = self.release(false);
            return Ok(json!({ "via": "hid-events", "released": released }));
        }
        if let Line::Open { target } = &line {
            return self.open(target);
        }
        let mapping = self.mapping(c.frame_seq.or(c.seq))?;
        let events = plan::plan(&line, &mapping)?;
        if target.is_some() && line.point().is_some() {
            self.validate_crop()?;
        }
        if self.cfg.mode == Mode::DryRun {
            let planned: Vec<String> = events.iter().map(ToString::to_string).collect();
            return Ok(json!({ "via": "dry-run", "planned": planned }));
        }
        let mode = self.cfg.mode;
        let mut user_escape = false;
        let mut cancelled = || {
            if let Some(monitor) = &mut self.monitor {
                for event in monitor() {
                    user_escape |= is_user_escape(event);
                    let decision = self.arbiter.observe(event, mode == Mode::Drive);
                    if decision != Decision::Ignore && self.interrupted != Some(Decision::KillAll) {
                        self.interrupted = Some(decision);
                    }
                }
            }
            self.stop.stopped() || self.interrupted.is_some()
        };
        let result = match self.b.input.post_checked(&events, mode, target, &mut cancelled) {
            Ok(via) => Ok(json!({ "via": via })),
            Err(e) => {
                // Part of the events may have gone out: let go of anything
                // the agent still holds before reporting the failure.
                let released = self.release_input();
                if !released.is_empty() {
                    self.log.push(format!("released after a failed post: {released:?}"));
                }
                Err(e)
            }
        };
        if user_escape && self.overlay.is_some() && self.interrupted.is_none() && !self.stopped() {
            let cleanup = self.clear_drawings();
            if result.is_ok() {
                cleanup?;
            } else if let Err(e) = cleanup {
                self.log.push(format!("drawing cleanup failed: {e}"));
            }
        }
        result
    }

    fn mapping(&self, seq: Option<u32>) -> Result<Mapping, String> {
        self.frames
            .iter()
            .find(|(s, _)| Some(*s) == seq)
            .map(|(_, m)| *m)
            .ok_or_else(|| "no_frame_mapping".into())
    }

    fn validate_crop(&mut self) -> Result<(), String> {
        self.b.capture.validate_layout()?;
        let display = self.cfg.scope.display();
        let bounds = self.b.capture.display_bounds(display).ok_or("unknown display")?;
        let plan = privacy::plan_capture(&self.cfg.scope, bounds, &self.b.capture.windows());
        if plan.as_ref().ok() != self.last_plan.as_ref() || plan.is_err() {
            self.invalidate_observations();
            return Err("stale_target".into());
        }
        Ok(())
    }

    fn draw(&mut self, spec: Spec, seq: Option<u32>, reference: Option<&ElementRef>) -> Result<Value, String> {
        if self.overlay.is_none() || self.draw_paused {
            return Err("draw_paused: drawing is disabled".into());
        }
        let target = self.binding().ok_or("no_target_app")?;
        let mut element = None;
        let place = if spec.needs_frame() {
            let m = self.mapping(seq)?;
            if self.guard.tripped().is_some() || self.b.probe.start_time(target.pid) != Some(target.start_time) {
                return Err("stale_target".into());
            }
            if let Some(n) = spec.element {
                let mut el = self.current_element(target, reference, n)?;
                el.value = None;
                element = Some(el);
            } else if reference.is_some() {
                return Err("bad_command: unexpected element reference".into());
            }
            self.validate_crop()?;
            spec.place(m, element.as_ref())?
        } else {
            Placement::default()
        };
        self.stop.check()?;
        self.overlay.as_mut().unwrap().draw(Drawing { spec, place, element })?;
        Ok(json!({"via":"overlay"}))
    }

    fn draw_feedback(&mut self) -> Result<(), String> {
        if self.session.is_some()
            && !self.stopped()
            && let Some(overlay) = self.overlay.as_mut()
        {
            for event in overlay.feedback()? {
                self.send(
                    ev::DRAW_EVENT,
                    &json!({"kind":event.kind,"by":event.by,"ids":event.ids}),
                )?;
            }
        }
        Ok(())
    }

    /// Let go of every key and button the agent holds (drive mode), as a stop
    /// does: a held mouse button goes back to where it went down first.
    /// Returns the names released; a failure is logged, never fatal.
    pub fn release_input(&mut self) -> Vec<String> {
        self.release(true)
    }

    fn release(&mut self, back: bool) -> Vec<String> {
        if self.cfg.mode.posts_nothing() {
            return Vec::new();
        }
        let res = if back {
            self.b.input.let_go()
        } else {
            self.b.input.release_all()
        };
        match res {
            Ok(names) => names,
            Err(e) => {
                self.log.push(format!("release failed: {e}"));
                Vec::new()
            }
        }
    }

    /// The OS user-input monitor, polled between brain messages and before
    /// every command.
    pub fn set_user_monitor(&mut self, monitor: UserMonitor) {
        self.monitor = Some(monitor);
    }

    /// Feed everything the user did since the last poll to the session.
    /// Returns the strongest decision (KillAll over Interrupt over Ignore).
    pub fn poll_user(&mut self) -> Result<Decision, String> {
        // A completed guide may keep its marks visible without capturing
        // further frames. The display and scale must still match the frame.
        if !self.stopped() && self.overlay.is_some() && Instant::now() >= self.next_layout_check {
            if let Err(error) = self.b.capture.validate_layout() {
                let _ = self.stop();
                return Err(error);
            }
            self.next_layout_check = Instant::now() + Duration::from_millis(250);
        }
        if !self.b.input.held().is_empty()
            && let Err(error) = self
                .b
                .input
                .validate_held()
                .and_then(|_| self.b.capture.validate_layout())
        {
            let _ = self.stop();
            return Err(error);
        }
        let events = match self.monitor.as_mut() {
            Some(m) => m(),
            None => return Ok(Decision::Ignore),
        };
        let mut strongest = Decision::Ignore;
        for e in events {
            match self.on_user_event(e)? {
                Decision::KillAll => strongest = Decision::KillAll,
                Decision::Interrupt if strongest == Decision::Ignore => strongest = Decision::Interrupt,
                _ => {}
            }
        }
        Ok(strongest)
    }

    /// `open "name"`: no input events. A session with a target app opens only
    /// that app (`Notepad` is `notepad.exe`). No model-controlled path,
    /// app name or command line is ever handed to an OS launcher.
    fn open(&self, name: &str) -> Result<Value, String> {
        let app = |s: &str| {
            let lower = s.trim().to_lowercase();
            lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
        };
        if let CaptureScope::Private { name: target, .. } = &self.cfg.scope
            && app(name) != app(target)
        {
            return Err("off_target_app".into());
        }
        if self.cfg.mode == Mode::DryRun {
            return Ok(json!({ "via": "dry-run", "planned": ["open"] }));
        }
        let via = self
            .b
            .input
            .ensure_open(self.binding().ok_or("no_target_app")?, self.cfg.mode)?;
        Ok(json!({"via":via}))
    }

    fn run_element(&mut self, c: &WireCommand, line: &Line) -> Result<Value, String> {
        let target = if let Some(target) = self.binding() {
            target
        } else if self.desktop_ax() {
            let scope = self.desktop.ok_or("stale_target")?;
            let seq = c.frame_seq.or(c.seq).ok_or("stale_target")?;
            let (_, m) = self
                .frames
                .iter()
                .find(|(s, _)| *s == seq && seq >= self.desktop_since)
                .ok_or("stale_target")?;
            if self.b.ax.foreground(m.region) != Some(scope) {
                self.invalidate_observations();
                return Err("stale_target".into());
            }
            self.desktop_read = None;
            scope.owner
        } else {
            return Err("no_target_app".into());
        };
        let n = match line {
            Line::PressElement { n } | Line::TypeElement { n, .. } | Line::FocusElement { n } => *n,
            _ => unreachable!(),
        };
        let current = self.current_element(target, c.element.as_ref(), n)?;
        self.act_on(target, current, n, line)
    }

    fn current_element(
        &mut self,
        target: TargetBinding,
        reference: Option<&ElementRef>,
        n: u32,
    ) -> Result<AxElement, String> {
        let r = reference.ok_or("bad_command: element line without a table")?;
        if n != r.n {
            return Err("bad_command: element id differs from the table reference".into());
        }
        let (_, table) = self.tables.iter().find(|(t, _)| *t == r.table).ok_or("stale_target")?;
        let el = table.iter().find(|e| e.n == Some(n)).cloned().ok_or("stale_target")?;
        // Foreground backends validate the live UIA reference in act.
        if self.desktop_ax() {
            return Ok(el);
        }
        // Re-read: the element must still be there with the same role, name and frame.
        let m = self.frames.back().map(|(_, m)| *m).ok_or("no_frame_mapping")?;
        let tree = self.b.ax.tree(target, m.region, m.frame)?;
        let (now, _) = privacy::element_table(&tree, target, m.frame);
        let same = |e: &AxElement| {
            e.role == el.role
                && (
                    e.title.as_ref(),
                    e.label.as_ref(),
                    e.placeholder.as_ref(),
                    e.id.as_ref(),
                ) == (
                    el.title.as_ref(),
                    el.label.as_ref(),
                    el.placeholder.as_ref(),
                    el.id.as_ref(),
                )
                && (e.x - el.x).abs() <= 1
                && (e.y - el.y).abs() <= 1
                && (e.w - el.w).abs() <= 1
                && (e.h - el.h).abs() <= 1
        };
        let mut current = now.into_iter().find(same).ok_or("stale_target")?;
        current.n = Some(n);
        Ok(current)
    }

    fn act_on(&mut self, target: TargetBinding, current: AxElement, n: u32, line: &Line) -> Result<Value, String> {
        let action = match line {
            Line::PressElement { .. } => AxAction::Press,
            Line::FocusElement { .. } => AxAction::Focus,
            Line::TypeElement { text, .. } => AxAction::Insert(text.clone()),
            _ => unreachable!(),
        };
        if current.enabled == Some(false) && action != AxAction::Focus {
            return Err("element_disabled".into());
        }
        let read_back = json!({ "role": current.role, "title": current.title, "label": current.label });
        if self.cfg.mode == Mode::DryRun {
            let verb = match action {
                AxAction::Press => "press",
                AxAction::Focus => "focus",
                AxAction::Insert(_) => "insert",
            };
            return Ok(json!({ "via": "dry-run", "planned": [format!("ax {verb} #{n}")], "element": read_back }));
        }
        self.stop.check()?;
        let via = self.b.ax.act(target, &current, &action)?;
        if via == "ax-value-verified" {
            return Ok(json!({"via":"ax-value","value_verified":true,"element":read_back}));
        }
        Ok(json!({ "via": via, "element": read_back }))
    }

    /// Feed one user input event from the OS monitor. Esc twice stops the
    /// session for good; other user input NACKs what is in flight.
    ///
    /// Takeover follows the macOS client: it applies while commands are in
    /// flight or the agent holds a key or button, and not in background or
    /// guide mode (the user keeps working elsewhere there). Esc twice applies
    /// in every mode. Both let go of whatever the agent holds.
    pub fn on_user_event(&mut self, e: UserEvent) -> Result<Decision, String> {
        let interrupts = !matches!(self.cfg.mode, Mode::Background | Mode::Guide);
        let managed_drive = self.cfg.mode == Mode::Drive && self.local_prompt == Some(true) && self.pending.is_none();
        let busy = interrupts && (managed_drive || !self.queue.is_empty() || !self.b.input.held().is_empty());
        let d = self.arbiter.observe(e, busy);
        // Release any held input before waiting on the overlay or transport.
        self.interrupt(d)?;
        if is_user_escape(e) && self.overlay.is_some() && !self.stopped() {
            self.clear_drawings()?;
        }
        Ok(d)
    }

    fn interrupt(&mut self, d: Decision) -> Result<Decision, String> {
        let scope = match d {
            Decision::Ignore => return Ok(d),
            Decision::Interrupt => NackScope::UserInput,
            Decision::KillAll => {
                self.stop.stop();
                NackScope::Escape
            }
        };
        let released = self.release_input();
        if self.cfg.mode == Mode::Drive && self.local_prompt.is_some() {
            // A delayed planner response must not resume a desktop task after takeover.
            self.stop.stop();
        }
        if self.stopped() {
            // Destroy active overlays immediately on Esc twice or managed takeover,
            // even before transport cleanup or caller teardown.
            self.overlay = None;
        }
        self.approved_commands.clear();
        self.deny_pending()?;
        self.wake = None;
        let cmd_ids: Vec<String> = self.queue.drain(..).map(|c| c.cmd_id).collect();
        let at = self.now();
        self.finished.extend(cmd_ids.iter().map(|id| CommandResult {
            cmd_id: id.clone(),
            ok: false,
            at,
            error: Some("bad_command: interrupted by the user".into()),
            observed: None,
        }));
        let nack = InputNack {
            scope,
            cmd_ids,
            released,
        };
        self.send(ev::INPUT_NACK, &nack)?;
        self.send_results()?;
        Ok(d)
    }

    /// `client.state` with the pointer and held keys. `frontmost` is the
    /// frontmost app instance; only the target's name is ever sent.
    pub fn send_state(
        &mut self,
        held: Vec<String>,
        pointer: Point,
        frontmost: Option<TargetBinding>,
    ) -> Result<(), String> {
        let state = ClientState {
            held,
            frontmost_app: privacy::frontmost_for_wire(frontmost, &self.cfg.scope),
            pointer,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
        };
        self.send(ev::CLIENT_STATE, &state)
    }
}

fn is_user_escape(e: UserEvent) -> bool {
    e.tag != safety::EVENT_TAG && matches!(e.kind, safety::UserEventKind::KeyDown { escape: true })
}

/// Exit, an error or a panic: never leave a key or button down.
impl<T: Transport> Drop for Client<T> {
    fn drop(&mut self) {
        let _ = self.release_input();
    }
}
