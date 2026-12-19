//! Private Windows drawing backend. The worker owns all HWNDs, COM
//! interfaces and bitmaps. Drawing never sends input or requests activation.

mod board;
mod guard;
mod paint;
mod panel;
mod pointer;
pub use pointer::Pointer;

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use powerdive_client_core::draw::{Drawing, Feedback, Overlay, PointPx, Rect, Shape};
use powerdive_client_core::privacy::TargetBinding;
use powerdive_client_core::safety::StopToken;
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
    exit: StopToken,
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
        let exit = StopToken::default();
        let worker_exit = exit.clone();
        let worker = thread::Builder::new()
            .name("powerdive-guide".into())
            .spawn(move || {
                let init = || {
                    let com = super::init()?;
                    let graphics = paint::Graphics::start()?;
                    let guard = Guard::new().map_err(|e| format!("overlay accessibility: {e}"))?;
                    Ok::<_, String>((graphics, guard, com))
                };
                let (_graphics, guard, _com) = match init() {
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
                    exit: worker_exit,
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
            exit,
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
        // Wake and abort the overlay thread without mutating the session's StopToken
        // or blocking on a full message channel.
        self.exit.stop();
        let _ = self.tx.try_send(Message::Exit);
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Paint {
    Done(bool),
    /// A tracked window moved or resized while painting; its panel was hidden
    /// and will repaint cleanly after the next layout refresh.
    Moved,
}

fn tracked_window_ids(
    panel_ids: impl IntoIterator<Item = isize>,
    board: &Board,
    selected_id: Option<isize>,
) -> Vec<isize> {
    let mut ids = Vec::new();
    let mut push = |id: isize| {
        if Some(id) != selected_id && !ids.contains(&id) {
            ids.push(id);
        }
    };
    for id in panel_ids {
        push(id);
    }
    for mark in &board.marks {
        push(mark.window);
    }
    if let Some((_, id, ..)) = &board.preview {
        push(*id);
    }
    ids
}

struct Scene {
    target: TargetBinding,
    display: Rect,
    companion: bool,
    stop: StopToken,
    exit: StopToken,
    animate: bool,
    guard: Guard,
    board: Board,
    windows: Vec<Window>,
    panels: HashMap<isize, Panel>,
    next_scan: Instant,
    next_layout: Instant,
}

impl Scene {
    fn stopped(&self) -> bool {
        self.stop.stopped() || self.exit.stopped()
    }

    fn flush_events(&mut self, notify: &SyncSender<Feedback>) {
        for e in self.board.events.drain(..) {
            let _ = notify.try_send(e);
        }
    }

    fn run(&mut self, rx: Receiver<Message>, notify: SyncSender<Feedback>, clicks: Receiver<Click>) {
        let mut repaint = false;
        let mut awaiting_layout = false;
        while !self.stopped() && panel::pump() {
            let wait_ms = if repaint || awaiting_layout { 16 } else { 32 };
            let message = match rx.recv_timeout(Duration::from_millis(wait_ms)) {
                Ok(Message::Exit) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
            };
            let now = Instant::now();
            if self.stopped() {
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
                    awaiting_layout = false;
                    if self.windows.first().is_none_or(|w| w.id != id) {
                        ready = Err("draw_secure_field: cannot verify the selected window".into());
                    }
                } else {
                    ready = Err("off_target_window: no selected window at that point".into());
                }
            } else if message.is_none() && active && now >= self.next_layout {
                dirty = self.refresh(now, None) || awaiting_layout;
                awaiting_layout = false;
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
                    let strict = !matches!(drawing.spec.shape, Shape::Clear | Shape::Erase);
                    let added = ready.and_then(|()| self.board.add(*drawing, &self.windows, now, self.animate));
                    match added {
                        Ok(()) => match self.paint(now, strict) {
                            Ok(Paint::Done(again)) => {
                                repaint = again;
                                awaiting_layout = false;
                                dirty = false;
                                self.flush_events(&notify);
                                let _ = reply.send(Ok(()));
                            }
                            Ok(Paint::Moved) => {
                                repaint = false;
                                awaiting_layout = true;
                                dirty = false;
                                self.flush_events(&notify);
                                let _ = reply.send(Ok(()));
                            }
                            Err(e) => {
                                self.board = before;
                                if e == "stale_target" {
                                    // The window moved during placement; keep existing
                                    // marks hidden until the next layout refresh.
                                    awaiting_layout = true;
                                    repaint = false;
                                    dirty = false;
                                } else {
                                    dirty = true;
                                }
                                let _ = reply.send(Err(e));
                            }
                        },
                        Err(e) => {
                            self.board = before;
                            let _ = reply.send(Err(e));
                        }
                    }
                }
                Some(Message::Clear(reply)) => {
                    self.board.clear_user();
                    self.panels.clear();
                    repaint = false;
                    awaiting_layout = false;
                    dirty = false;
                    // Deliver feedback before replying so caller draw_feedback() sees it immediately.
                    self.flush_events(&notify);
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
            if (dirty || repaint) && !awaiting_layout {
                match self.paint(now, false) {
                    Ok(Paint::Done(again)) => repaint = again,
                    Ok(Paint::Moved) => {
                        repaint = false;
                        awaiting_layout = true;
                    }
                    Err(_) => {
                        self.flush_events(&notify);
                        let ids = self.board.marks.drain(..).filter_map(|m| m.drawing.spec.id).collect();
                        self.panels.clear();
                        self.board = Board::default();
                        repaint = false;
                        awaiting_layout = false;
                        let _ = notify.try_send(Feedback {
                            kind: "cleared",
                            by: "client",
                            ids,
                        });
                    }
                }
            }
            self.flush_events(&notify);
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
        // animation we need geometry for our existing tracked windows alone.
        let selected_id = selected.as_ref().map(|w| w.hwnd);
        let tracked = tracked_window_ids(self.panels.keys().copied(), &self.board, selected_id);
        for raw in selected
            .into_iter()
            .chain(tracked.into_iter().map(|id| probe::raw_window(probe::hwnd(id))))
        {
            if self.stopped() {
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
                    let Ok(read) = self.guard.scan(id, self.target, &self.stop, &self.exit) else {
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

    fn paint(&mut self, now: Instant, strict: bool) -> Result<Paint, String> {
        let mut animate_more = false;
        let mut moved = false;
        let preview = self.board.preview.as_ref();
        let last = self.board.marks.last().map(|m| m.start);
        let mut pixels = 0.;
        let mut live = Vec::new();
        for w in &self.windows {
            self.stop.check()?;
            self.exit.check()?;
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
            self.exit.check()?;
            // UIA and painting may have taken time. A valid process alone
            // does not prove that its window is still here on this desktop.
            let raw = probe::raw_window(probe::hwnd(w.id));
            if !raw.on_screen()
                || winlist::owner(&raw).0 != self.target.pid
                || probe::start_time(self.target.pid) != Some(self.target.start_time)
            {
                panel.hide();
                return Err("stale_target".into());
            }
            if raw.rect() != w.rect {
                panel.hide();
                if strict {
                    return Err("stale_target".into());
                }
                moved = true;
                live.push(w.id);
                continue;
            }
            panel.show(w)?;
            live.push(w.id);
        }
        self.panels.retain(|id, _| live.contains(id));
        Ok(if moved { Paint::Moved } else { Paint::Done(animate_more) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use powerdive_client_core::draw::Placement;
    use powerdive_client_core::lines::{Line as Command, parse};

    fn raw(hwnd: isize, pid: u32, bounds: [i32; 4]) -> winlist::RawWindow {
        winlist::RawWindow {
            hwnd,
            pid,
            visible: true,
            extended_bounds: bounds,
            ..Default::default()
        }
    }

    #[test]
    fn anchor_selects_topmost_target_window_on_display_even_under_occlusion() {
        let display = [0., 0., 1920., 1080.];
        let mut minimized = raw(10, 42, [100, 100, 500, 400]);
        minimized.iconic = true;
        let mut cloaked = raw(11, 42, [100, 100, 500, 400]);
        cloaked.cloaked = true;
        let off_display = raw(12, 42, [-800, 100, -100, 400]);
        let occluder = raw(1, 99, [100, 100, 500, 400]);
        let top_target = raw(2, 42, [100, 100, 500, 400]);
        let covered_target = raw(3, 42, [100, 100, 600, 500]);
        let windows = vec![
            occluder,
            minimized,
            cloaked,
            off_display,
            top_target.clone(),
            covered_target.clone(),
        ];

        assert_eq!(
            Anchor::At([250., 250.])
                .select(windows.clone(), 42, display)
                .map(|w| w.hwnd),
            Some(2),
            "occluder skipped; topmost visible target owns the overlap"
        );
        assert_eq!(
            Anchor::At([550., 450.])
                .select(windows.clone(), 42, display)
                .map(|w| w.hwnd),
            Some(3),
            "non-overlapped region selects the second target window"
        );
        assert_eq!(
            Anchor::Top.select(windows.clone(), 42, display).map(|w| w.hwnd),
            Some(2)
        );
        assert!(Anchor::At([50., 50.]).select(windows, 42, display).is_none());

        // UWP Store frame attributed to the hosted app's PID.
        let mut uwp = raw(50, 500, [100, 100, 400, 400]);
        uwp.class = winlist::FRAME_HOST_CLASS.into();
        uwp.frame_host = true;
        uwp.hosted = vec![(winlist::CORE_WINDOW_CLASS.into(), 77, 51)];
        assert_eq!(
            Anchor::At([200., 200.]).select(vec![uwp], 77, display).map(|w| w.hwnd),
            Some(50)
        );
    }

    #[test]
    fn tracked_window_ids_unions_panels_marks_and_preview_without_selected() {
        let Command::Draw(spec) = parse("point 50 50").unwrap() else {
            panic!()
        };
        let mut board = Board::default();
        let w = Window {
            id: 20,
            rect: [0., 0., 200., 200.],
            clip: [0., 0., 200., 200.],
            scale: 1.,
            scan: board::Scan::default(),
        };
        let now = Instant::now();
        board
            .add(
                Drawing {
                    spec,
                    place: Placement::at([50., 50.]),
                    element: None,
                },
                &[w],
                now,
                false,
            )
            .unwrap();
        board.preview = Some(("cmd".into(), 30, [60., 60.], now));
        assert_eq!(tracked_window_ids([10, 20], &board, Some(10)), vec![20, 30]);
        assert_eq!(tracked_window_ids([10], &board, None), vec![10, 20, 30]);
    }
}
