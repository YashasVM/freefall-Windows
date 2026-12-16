//! Private Windows drawing backend. The worker owns all HWNDs, COM
//! interfaces and bitmaps. Drawing never sends input or requests activation.

mod board;
mod guard;
mod paint;
mod panel;

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use freefall_client_core::draw::{Drawing, Feedback, Overlay, PointPx, Rect, Shape};
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::safety::StopToken;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, SPI_GETCLIENTAREAANIMATION, SystemParametersInfoW, WindowFromPoint,
};
use windows::core::BOOL;

use super::{monitor::Click, probe};
use crate::winlist;
use board::{Board, Window, contains, intersection, padded};
use guard::Guard;
use panel::Panel;

type Reply = SyncSender<Result<(), String>>;
enum Message {
    Draw(Box<Drawing>, Reply),
    Clear(Reply),
    Preview(String, Option<PointPx>),
    Exit,
}

#[derive(Clone, Copy)]
enum Anchor {
    Top,
    At(PointPx),
}

impl Anchor {
    fn select(self, windows: Vec<winlist::RawWindow>, pid: u32, display: Rect) -> Option<winlist::RawWindow> {
        // The first match in capture order owns this point. If its UIA read
        // fails, never fall back to a covered window in the same process.
        windows.into_iter().find(|raw| {
            raw.on_screen()
                && winlist::owner(raw).0 == pid
                && intersection(raw.rect(), display).is_some_and(|clip| match self {
                    Self::Top => true,
                    Self::At(p) => contains(clip, p),
                })
        })
    }
}

pub(crate) struct Renderer {
    tx: SyncSender<Message>,
    events: Receiver<Feedback>,
    worker: Option<JoinHandle<()>>,
    companion: bool,
    stop: StopToken,
}

impl Renderer {
    pub fn start(
        target: TargetBinding,
        display: Rect,
        companion: bool,
        stop: StopToken,
        clicks: Receiver<Click>,
    ) -> Result<Self, String> {
        let (tx, rx) = sync_channel(8);
        let (notify, events) = sync_channel(32);
        let (ready, started) = sync_channel(1);
        let cancel = stop.clone();
        let worker = thread::Builder::new()
            .name("freefall-guide".into())
            .spawn(move || {
                let init = || {
                    super::init()?;
                    let graphics = paint::Graphics::start()?;
                    let guard = Guard::new().map_err(|e| format!("overlay accessibility: {e}"))?;
                    Ok::<_, String>((graphics, guard))
                };
                let (_graphics, guard) = match init() {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                let mut scene = Scene {
                    target,
                    display,
                    companion,
                    guard,
                    stop: cancel,
                    animate: animations(),
                    board: Board::default(),
                    windows: Vec::new(),
                    panels: HashMap::new(),
                    next_scan: Instant::now(),
                    next_layout: Instant::now(),
                };
                if ready.send(Ok(())).is_ok() {
                    scene.run(rx, notify, clicks);
                }
            })
            .map_err(|e| e.to_string())?;
        started
            .recv_timeout(Duration::from_secs(4))
            .map_err(|_| "overlay worker failed to start")??;
        Ok(Self {
            tx,
            events,
            worker: Some(worker),
            companion,
            stop,
        })
    }

    fn request(&self, msg: impl FnOnce(Reply) -> Message) -> Result<(), String> {
        self.stop.check()?;
        let (reply, rx) = sync_channel(1);
        self.tx
            .try_send(msg(reply))
            .map_err(|_| "draw_paused: overlay unavailable")?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            self.stop.check()?;
            match rx.recv_timeout(Duration::from_millis(20)) {
                Ok(result) => return result,
                Err(RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
                _ => {
                    self.stop.stop();
                    return Err("overlay did not respond".into());
                }
            }
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        let _ = self.tx.send(Message::Exit);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Overlay for Renderer {
    fn draw(&mut self, drawing: Drawing) -> Result<(), String> {
        self.request(|reply| Message::Draw(Box::new(drawing), reply))
    }
    fn clear_user(&mut self) -> Result<(), String> {
        self.request(Message::Clear)
    }
    fn feedback(&mut self) -> Result<Vec<Feedback>, String> {
        if self.worker.as_ref().is_none_or(JoinHandle::is_finished) && !self.stop.stopped() {
            return Err("overlay worker exited".into());
        }
        Ok(self.events.try_iter().collect())
    }
    fn preview(&mut self, id: &str, point: Option<PointPx>) {
        if self.companion && id.len() <= 256 {
            let _ = self.tx.try_send(Message::Preview(id.to_owned(), point));
        }
    }
}

fn animations() -> bool {
    let mut enabled = BOOL(0);
    // SAFETY: Windows writes one BOOL. A failure prefers reduced motion.
    unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut enabled as *mut BOOL).cast()),
            Default::default(),
        )
        .is_ok()
            && enabled.as_bool()
    }
}

struct Scene {
    target: TargetBinding,
    display: Rect,
    companion: bool,
    stop: StopToken,
    animate: bool,
    guard: Guard,
    board: Board,
    windows: Vec<Window>,
    panels: HashMap<isize, Panel>,
    next_scan: Instant,
    next_layout: Instant,
}

impl Scene {
    fn run(&mut self, rx: Receiver<Message>, notify: SyncSender<Feedback>, clicks: Receiver<Click>) {
        let mut repaint = false;
        while !self.stop.stopped() && panel::pump() {
            let message = match rx.recv_timeout(Duration::from_millis(if repaint { 16 } else { 32 })) {
                Ok(Message::Exit) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
            };
            let now = Instant::now();
            if self.stop.stopped() {
                break;
            }
            let active = !self.board.marks.is_empty() || self.board.preview.is_some();
            let mut dirty = false;
            // A user clear or a withdrawn preview must never wait for a new
            // UIA scan. Lookup fresh geometry only for marks being added.
            let anchor = match &message {
                Some(Message::Draw(d, _)) if !matches!(d.spec.shape, Shape::Clear | Shape::Erase) => {
                    Some(if d.spec.auto_place() {
                        Anchor::Top
                    } else {
                        Anchor::At(d.place.anchor)
                    })
                }
                Some(Message::Preview(_, Some(p))) => Some(Anchor::At(*p)),
                _ => None,
            };
            let mut ready = Ok(());
            if let Some(anchor) = anchor {
                if let Some(raw) = anchor.select(probe::raw_windows(), self.target.pid, self.display) {
                    let id = raw.hwnd;
                    dirty = self.refresh(now, Some(raw));
                    if self.windows.first().is_none_or(|w| w.id != id) {
                        ready = Err("draw_secure_field: cannot verify the selected window".into());
                    }
                } else {
                    ready = Err("off_target_window: no selected window at that point".into());
                }
            } else if message.is_none() && active && now >= self.next_layout {
                dirty = self.refresh(now, None);
            }
            for (x, y, right) in clicks.try_iter() {
                if !active {
                    continue;
                }
                // SAFETY: the transparent window is skipped by hit testing.
                let root = unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) };
                dirty |= self.board.click(root.0 as isize, [f64::from(x), f64::from(y)], right);
            }
            if active {
                dirty |= self.board.update(&self.windows, now);
                dirty |= self.animate && self.board.marks.iter().any(|m| m.opacity(now) < 1.);
            }
            match message {
                Some(Message::Draw(drawing, reply)) => {
                    // Reject a failed placement without evicting any existing mark.
                    let before = self.board.clone();
                    let result = ready
                        .and_then(|()| self.board.add(*drawing, &self.windows, now, self.animate))
                        .and_then(|()| self.paint(now));
                    match result {
                        Ok(again) => {
                            repaint = again;
                            dirty = false;
                            let _ = reply.send(Ok(()));
                        }
                        Err(e) => {
                            self.board = before;
                            dirty = true;
                            let _ = reply.send(Err(e));
                        }
                    }
                }
                Some(Message::Clear(reply)) => {
                    self.board.clear_user();
                    self.panels.clear();
                    repaint = false;
                    let _ = reply.send(Ok(()));
                }
                Some(Message::Preview(id, point)) if self.companion => {
                    if let Some(point) = point {
                        self.board.preview = self
                            .windows
                            .first()
                            .filter(|w| ready.is_ok() && !w.protected(padded([point[0], point[1], 0., 0.], 4.)))
                            .map(|w| (id, w.id, point, now));
                    } else if self.board.preview.as_ref().is_some_and(|(name, ..)| *name == id) {
                        self.board.preview = None;
                    }
                    dirty = true;
                }
                _ => {}
            }
            if dirty || repaint {
                match self.paint(now) {
                    Ok(again) => repaint = again,
                    Err(_) => {
                        self.panels.clear();
                        self.board = Board::default();
                        repaint = false;
                        let _ = notify.try_send(Feedback {
                            kind: "cleared",
                            by: "client",
                            ids: Vec::new(),
                        });
                    }
                }
            }
            for e in self.board.events.drain(..) {
                let _ = notify.try_send(e);
            }
        }
        self.panels.clear();
    }

    fn refresh(&mut self, now: Instant, selected: Option<winlist::RawWindow>) -> bool {
        let mut changed = false;
        let mut old = std::mem::take(&mut self.windows);
        let previous_count = old.len();
        let scan = now >= self.next_scan;
        self.next_layout = now + Duration::from_millis(50);
        if scan {
            self.next_scan = now + Duration::from_millis(250);
        }
        // Enumerate the desktop only on a new placement. During movement or
        // animation we need geometry for our existing panels alone.
        let selected_id = selected.as_ref().map(|w| w.hwnd);
        let tracked = self.panels.keys().copied().filter(|id| Some(*id) != selected_id);
        for raw in selected
            .into_iter()
            .chain(tracked.map(|id| probe::raw_window(probe::hwnd(id))))
        {
            if self.stop.stopped() {
                break;
            }
            if !raw.on_screen() || winlist::owner(&raw).0 != self.target.pid {
                continue;
            }
            let id = raw.hwnd;
            let rect = raw.rect();
            let Some(clip) = intersection(rect, self.display) else {
                continue;
            };
            if probe::start_time(self.target.pid) != Some(self.target.start_time) {
                break;
            }
            let previous = old.iter().position(|w| w.id == id).map(|i| old.swap_remove(i));
            let moved = previous.as_ref().is_none_or(|w| w.rect != rect);
            if moved && let Some(panel) = self.panels.get(&id) {
                panel.hide();
                if self.board.preview.as_ref().is_some_and(|(_, window, ..)| *window == id) {
                    self.board.preview = None;
                }
            }
            // SAFETY: read-only DPI query. Coordinates are already physical.
            let scale = f64::from(unsafe { GetDpiForWindow(probe::hwnd(id)) }.max(96)) / 96.;
            changed |= moved || previous.as_ref().is_some_and(|w| w.scale != scale);
            let geometry = match previous {
                Some(w) if !moved && !scan && Some(id) != selected_id => w.scan,
                previous => {
                    let Ok(read) = self.guard.scan(id, self.target, &self.stop) else {
                        continue;
                    };
                    changed |= previous.is_none_or(|w| w.scan.protected != read.protected);
                    read
                }
            };
            let window = Window {
                id,
                rect,
                clip,
                scale,
                scan: geometry,
            };
            if !moved
                && let Some(panel) = self.panels.get(&id)
                && panel.position(&window).is_err()
            {
                continue;
            }
            self.windows.push(window);
        }
        changed || previous_count != self.windows.len()
    }

    fn paint(&mut self, now: Instant) -> Result<bool, String> {
        let mut animate_more = false;
        let preview = self.board.preview.as_ref();
        let last = self.board.marks.last().map(|m| m.start);
        let mut pixels = 0.;
        let mut live = Vec::new();
        for w in &self.windows {
            self.stop.check()?;
            let fly = preview.filter(|(_, id, ..)| *id == w.id);
            if fly.is_none() && !self.board.marks.iter().any(|m| m.window == w.id) {
                continue;
            }
            pixels += w.clip[2] * w.clip[3];
            if pixels > 24_000_000. {
                return Err("draw_limit: overlay surface budget".into());
            }
            let panel = match self.panels.entry(w.id) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => e.insert(Panel::new(w)?),
            };
            {
                let canvas = panel.canvas(w)?;
                for m in self.board.marks.iter_mut().filter(|m| m.window == w.id) {
                    let companion = self.companion && preview.is_none() && Some(m.start) == last;
                    animate_more |= canvas.mark(w, m, now, companion, self.animate)?;
                }
                if let Some((_, _, [x, y], start)) = fly {
                    let u = if self.animate {
                        (now.duration_since(*start).as_secs_f64() / 0.32).min(1.)
                    } else {
                        1.
                    };
                    let dx = 60. * w.scale * (1. - u).powi(2);
                    canvas.companion([x + dx, y - 90. * u * (1. - u) * w.scale], w.scale, 1.)?;
                    animate_more |= u < 1.;
                }
                canvas.finish()?;
            }
            self.stop.check()?;
            // UIA and painting may have taken time. A valid process alone
            // does not prove that its window is still here on this desktop.
            let raw = probe::raw_window(probe::hwnd(w.id));
            if !raw.on_screen()
                || raw.rect() != w.rect
                || winlist::owner(&raw).0 != self.target.pid
                || probe::start_time(self.target.pid) != Some(self.target.start_time)
            {
                return Err("stale_target".into());
            }
            panel.show(w)?;
            live.push(w.id);
        }
        self.panels.retain(|id, _| live.contains(id));
        Ok(animate_more)
    }
}
