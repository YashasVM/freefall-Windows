//! Input. Background mode: window messages posted to the bound target only
//! (the window under the point, or the target's focused window), checked
//! against the target's pid and start time; the pointer never moves.
//! Drive mode: SendInput records tagged with EVENT_TAG in dwExtraInfo,
//! refused while the user holds a modifier (keys the agent holds aside), kept
//! on the target's window in Private mode; what the agent holds is tracked
//! and released (`keys::drive`, `Input::release_all`).

mod drag;
use std::time::Duration;

use powerdive_client_core::backend::Input;
use powerdive_client_core::plan::{Held, PlannedEvent};
use powerdive_client_core::privacy::TargetBinding;
use powerdive_client_core::protocol::Mode;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS,
    KEYBDINPUT, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS, MOUSEINPUT, MapVirtualKeyW, SendInput, VIRTUAL_KEY, VkKeyScanExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics, GetWindowThreadProcessId,
    PostMessageW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WindowFromPoint,
};

use super::probe;
use crate::background::{self, Msg};
use crate::keys::{self, EXTRA_INFO, Record};
use crate::winlist;

/// Holds what the agent holds down in drive mode, so the modifier guard
/// skips it and `release_all` lets go of it.
#[derive(Default)]
pub struct WinInput {
    allowed: Vec<TargetBinding>,
    held: Held,
    owner: Option<HoldOwner>,
}

#[derive(Clone, Copy)]
struct HoldOwner {
    front: HWND,
    process: TargetBinding,
    screen: keys::VirtualScreen,
    layout: HKL,
}

impl HoldOwner {
    fn valid(&self) -> bool {
        // SAFETY: plain queries, rechecking the foreground after the slower probes.
        screen_and_layout() == (self.screen, self.layout)
            && owned_by(self.front, self.process)
            && unsafe { GetForegroundWindow() } == self.front
    }
}

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("input: {what}: {e}")
}

/// The window is the bound instance's (same pid, same start time).
fn owned_by(h: HWND, target: TargetBinding) -> bool {
    !h.0.is_null() && probe::pid_of(h) == target.pid && probe::start_time(target.pid) == Some(target.start_time)
}

pub(crate) fn in_front(target: TargetBinding) -> bool {
    // SAFETY: only query the caller's input desktop. A secure desktop or
    // foreground transition must never authorize an action.
    unsafe {
        let front = GetForegroundWindow();
        owned_by(front, target) && GetCursorPos(&mut POINT::default()).is_ok() && GetForegroundWindow() == front
    }
}

/// The target's control that takes keys: the thread's focus window; when
/// that is null (the app is in the background, so Windows reports no
/// focus), the caret's window, then the thread's active window, then the
/// topmost window. Each candidate must belong to the target.
fn top_window(target: TargetBinding) -> Result<HWND, String> {
    let windows = probe::windows();
    let top = winlist::paint_order(&windows, target)
        .last()
        .map(|(h, _)| probe::hwnd(*h))
        .ok_or("off_target_window")?;
    // A Store app's input thread is its CoreWindow's, not the frame host's.
    Ok(probe::hwnd(probe::owner_of(top).1))
}

fn focus_window(top: HWND, target: TargetBinding) -> Result<HWND, String> {
    if !owned_by(top, target) {
        return Err("off_target_window".into());
    }
    // SAFETY: plain queries on a window of the target.
    unsafe {
        let thread = GetWindowThreadProcessId(top, None);
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        if thread == 0 || GetGUIThreadInfo(thread, &mut gui).is_err() {
            return Err("off_target_window: cannot verify focus".into());
        }
        let candidates = [gui.hwndFocus, gui.hwndCaret, gui.hwndActive].map(|h| h.0 as isize);
        let h = probe::hwnd(winlist::first_window(&candidates, top.0 as isize));
        if !owned_by(h, target) {
            return Err("off_target_window".into());
        }
        Ok(h)
    }
}

fn check_stop(cancelled: &mut dyn FnMut() -> bool) -> Result<(), String> {
    if cancelled() {
        Err("input: cancelled".into())
    } else {
        Ok(())
    }
}

fn background(
    events: &[PlannedEvent],
    target: TargetBinding,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<&'static str, String> {
    let msgs = background::messages(events)?;
    let mut focus = None;
    let mut key_window = || -> Result<HWND, String> {
        if let Some((top, original)) = focus {
            if focus_window(top, target)? != original {
                return Err("off_target_window: focus changed".into());
            }
            return Ok(original);
        }
        let top = top_window(target)?;
        let h = focus_window(top, target)?;
        focus = Some((top, h));
        Ok(h)
    };
    let mut pointer = None;
    for m in msgs {
        check_stop(cancelled)?;
        let mut post = |h: HWND, msg: u32, wparam: usize, lparam: isize| {
            if !owned_by(h, target) {
                return Err("off_target_window".into());
            }
            check_stop(cancelled)?;
            // SAFETY: copies scalar arguments to a freshly verified target.
            unsafe { PostMessageW(Some(h), msg, WPARAM(wparam), LPARAM(lparam)) }.map_err(err("post"))
        };
        match m {
            Msg::Mouse { msg, x, y, wparam } => {
                let screen = POINT {
                    x: x.floor() as i32,
                    y: y.floor() as i32,
                };
                // SAFETY: plain queries; the result is checked before use.
                let h = unsafe { WindowFromPoint(screen) };
                if !owned_by(h, target) {
                    return Err("off_target_window".into());
                }
                let mut client = screen;
                // SAFETY: valid window and out pointer.
                if !unsafe { ScreenToClient(h, &mut client) }.as_bool() {
                    return Err("input: cannot convert screen coordinates".into());
                }
                if *pointer.get_or_insert(h) != h {
                    return Err("off_target_window: pointer target changed".into());
                }
                post(h, msg, wparam, background::checked_point(client.x, client.y)?)?;
            }
            Msg::Wheel { msg, x, y, delta } => {
                let screen = POINT {
                    x: x.floor() as i32,
                    y: y.floor() as i32,
                };
                // SAFETY: as above.
                let h = unsafe { WindowFromPoint(screen) };
                if !owned_by(h, target) {
                    return Err("off_target_window".into());
                }
                post(
                    h,
                    msg,
                    ((delta as u16) as usize) << 16,
                    background::checked_point(screen.x, screen.y)?,
                )?;
            }
            Msg::Key { msg, vk } => {
                let h = key_window()?;
                // SAFETY: a pure mapping call.
                let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) };
                let extended = keys::EXTENDED_VKS.contains(&vk);
                post(h, msg, vk as usize, background::key_lparam(msg, scan, extended))?;
            }
            Msg::Char { unit } => {
                let h = key_window()?;
                post(h, background::WM_CHAR, unit as usize, 1)?;
            }
            Msg::Sleep { ms } => keys::wait_checked(ms, &mut sleep, &mut || check_stop(cancelled))?,
        }
    }
    Ok("pid-events")
}

fn sleep(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

fn input(r: &Record) -> Option<INPUT> {
    Some(match *r {
        Record::Mouse { dx, dy, data, flags } => INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data as u32,
                    dwFlags: MOUSE_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: EXTRA_INFO,
                },
            },
        },
        Record::Key { vk, scan, flags } => INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: KEYBD_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: EXTRA_INFO,
                },
            },
        },
        Record::Sleep { .. } => return None,
    })
}

/// One SendInput call; returns how many records Windows accepted.
fn send(records: &[Record]) -> usize {
    let inputs: Vec<INPUT> = records.iter().filter_map(input).collect();
    if inputs.is_empty() {
        return records.len();
    }
    // SAFETY: a slice of fully initialized INPUT records.
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) as usize }
}

/// The virtual screen and the foreground thread's keyboard layout.
fn screen_and_layout() -> (keys::VirtualScreen, HKL) {
    // SAFETY: system metrics and the foreground thread's layout are plain reads.
    unsafe {
        let screen = [
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        ];
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        (screen, GetKeyboardLayout(thread))
    }
}

fn layout_fn(layout: HKL) -> impl Fn(char) -> Option<i16> {
    move |c| {
        let mut units = [0u16; 2];
        // SAFETY: VkKeyScanExW is a pure lookup in the layout.
        (c.encode_utf16(&mut units).len() == 1).then(|| unsafe { VkKeyScanExW(units[0], layout) })
    }
}

pub(crate) fn cursor() -> Result<POINT, String> {
    let mut p = POINT::default();
    // SAFETY: writable stack output.
    unsafe { GetCursorPos(&mut p) }.map_err(err("cursor"))?;
    Ok(p)
}

pub(crate) fn mouse_busy() -> bool {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2};
    // SAFETY: button state query only.
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
        .iter()
        .any(|k| unsafe { GetAsyncKeyState(k.0.into()) } < 0)
}

#[test]
fn focus_changes_are_expected_between_fullscreen_mouse_events() {
    use PlannedEvent::*;
    let button = powerdive_client_core::lines::Button::Left;
    let mouse = [MouseMove { x: -10., y: 40. }, MouseDown { button }, MouseUp { button }];
    assert!(!pin_focus(false, &mouse[2..]));
    assert!(!pin_focus(false, &mouse));
    assert!(pin_focus(true, &mouse));
    assert!(pin_focus(false, &[Unicode { text: "a".into() }]));
}
#[test]
fn cursor_rounding_at_negative_display_origins() {
    let end = POINT { x: -1920, y: -300 };
    assert!(near(end, POINT { x: -1919, y: -302 }));
    assert!(!near(end, POINT { x: -1917, y: -300 }));
}
fn near(a: POINT, b: POINT) -> bool {
    a.x.abs_diff(b.x) <= 2 && a.y.abs_diff(b.y) <= 2
}

fn pin_focus(private: bool, events: &[PlannedEvent]) -> bool {
    private
        || events.iter().any(|e| {
            matches!(
                e,
                PlannedEvent::KeyDown { .. } | PlannedEvent::KeyUp { .. } | PlannedEvent::Unicode { .. }
            )
        })
}

fn interpolate(a: POINT, b: POINT, t: f64) -> POINT {
    let f = t * t * (3.0 - 2.0 * t);
    let axis = |x: i32, y: i32| (x as f64 + (y as f64 - x as f64) * f).round() as i32;
    POINT {
        x: axis(a.x, b.x),
        y: axis(a.y, b.y),
    }
}

fn click_point(events: &[PlannedEvent], held: &Held) -> Option<POINT> {
    use PlannedEvent::*;
    match events {
        [MouseMove { x, y }, MouseDown { button }, MouseUp { button: up }, ..]
            if button == up && held.names().len() == held.keys().len() =>
        {
            Some(POINT {
                x: x.floor() as i32,
                y: y.floor() as i32,
            })
        }
        _ => None,
    }
}

static PACE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
pub fn set_pace(pace: u8) {
    PACE.store(pace, std::sync::atomic::Ordering::Relaxed);
}
fn animate_click(pace: u8) -> bool {
    pace == 2 // Deliberate
}

#[test]
fn only_deliberate_clicks_wait_for_animation() {
    assert!(!animate_click(0));
    assert!(!animate_click(1));
    assert!(animate_click(2));
}

pub(crate) fn glide(end: POINT, mut check: impl FnMut() -> Result<(), String>) -> Result<(), String> {
    let start = cursor()?;
    let mut expected = start;
    let screen = screen_and_layout().0;
    let distance = (end.x as f64 - start.x as f64).hypot(end.y as f64 - start.y as f64);
    let animated = animate_click(PACE.load(std::sync::atomic::Ordering::Relaxed));
    let duration = (distance.sqrt() * 5.0).clamp(32.0, 210.0) * 1.8;
    let began = std::time::Instant::now();
    loop {
        if animated && distance > 1.0 {
            sleep(8);
        }
        check()?;
        if mouse_busy() || screen_and_layout().0 != screen || !near(cursor()?, expected) {
            return Err("input: mouse or screen changed".into());
        }
        let t = if !animated || distance <= 1.0 {
            1.0
        } else {
            (began.elapsed().as_secs_f64() * 1000.0 / duration).min(1.0)
        };
        let p = interpolate(start, end, t);
        let records = keys::records(
            &[PlannedEvent::MouseMove {
                x: p.x.into(),
                y: p.y.into(),
            }],
            screen,
        )?;
        if send(&records) != 1 {
            return Err("input: cursor movement blocked (check UIPI/elevation)".into());
        }
        // Windows clips intermediate points in gaps between monitors.
        expected = cursor()?;
        if t >= 1.0 {
            if !near(expected, end) {
                return Err("input: cursor missed target".into());
            }
            return check();
        }
    }
}

impl WinInput {
    pub(super) fn allow_apps(mut self, apps: Vec<TargetBinding>) -> Self {
        self.allowed = apps;
        self
    }

    fn drive(
        &mut self,
        events: &[PlannedEvent],
        target: Option<TargetBinding>,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<&'static str, String> {
        self.validate_held()?;
        // Pin the foreground window and process for this command. A focus
        // change cannot redirect the rest of a shortcut or Unicode string.
        // SAFETY: read-only foreground query.
        let front = unsafe { GetForegroundWindow() };
        let pid = probe::pid_of(front);
        let pinned = pin_focus(target.is_some(), events);
        if pinned {
            probe::check_input_access(pid)?;
        }
        let identity = TargetBinding {
            pid,
            start_time: if pinned {
                probe::start_time(pid).ok_or("input: cannot verify foreground process (check elevation/UIPI)")?
            } else {
                probe::start_time(pid).unwrap_or_default()
            },
        };
        let (screen, layout) = screen_and_layout();
        let owner = HoldOwner {
            front,
            process: identity,
            screen,
            layout,
        };
        let allowed = &self.allowed;
        let mut check = |batch: &[PlannedEvent], held: &Held| {
            check_stop(cancelled)?;
            if !allowed.is_empty() {
                let accepts = |h| allowed.iter().any(|&app| owned_by(h, app));
                // Check both endpoints before pressing, then check the actual
                // hit window again at each irreversible pointer boundary.
                if batch.len() == 1
                    && matches!(
                        batch[0],
                        PlannedEvent::MouseDown { .. } | PlannedEvent::MouseUp { .. } | PlannedEvent::Scroll { .. }
                    )
                {
                    let point = cursor()?;
                    if !accepts(unsafe { WindowFromPoint(point) }) {
                        return Err("off_target_window: outside approved apps".into());
                    }
                }
                if pin_focus(false, batch) && !accepts(front) {
                    return Err("off_target_window: foreground app not approved".into());
                }
                if batch.iter().any(|e| {
                    matches!(e,PlannedEvent::KeyDown { key }
                    if matches!(key.as_str(), "win" | "windows" | "command" | "cmd" | "meta"))
                }) {
                    return Err("off_target_window: desktop shortcuts unavailable in restricted task".into());
                }
            }
            // SAFETY: system queries only. No dispatch until every check succeeds.
            keys::modifier_guard(&|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0, &keys::held_vks(held))?;
            if let Some(target) = target {
                let mut cursor = POINT::default();
                // SAFETY: valid output pointer, fail closed on a locked desktop.
                unsafe { GetCursorPos(&mut cursor) }.map_err(err("cursor"))?;
                let on_target = |x: f64, y: f64| {
                    // SAFETY: point query, then verify the complete process identity.
                    owned_by(
                        unsafe {
                            WindowFromPoint(POINT {
                                x: x.floor() as i32,
                                y: y.floor() as i32,
                            })
                        },
                        target,
                    )
                };
                keys::require_on_target(
                    batch,
                    (cursor.x as f64, cursor.y as f64),
                    &on_target,
                    identity == target,
                )?;
                if target != identity {
                    return Err("off_target_window: the target app is not in front".into());
                }
            }
            if (pin_focus(target.is_some(), batch) && !owner.valid()) || screen_and_layout().0 != screen {
                return Err("off_target_window: foreground or layout changed".into());
            }
            if matches!(batch, [PlannedEvent::MouseDown { .. } | PlannedEvent::Scroll { .. }]) {
                // SAFETY: read-only hit test at the actual cursor.
                let point = cursor()?;
                probe::check_input_access(probe::pid_of(unsafe { WindowFromPoint(point) }))?;
            }
            check_stop(cancelled)
        };
        // drive_checked preflights the full plan before checking individual events.
        let destination = click_point(events, &self.held);
        let click_hit = destination.map(drag::Hit::at).transpose()?;
        if !allowed.is_empty() {
            for event in events {
                if let PlannedEvent::MouseMove { x, y } = event {
                    let point = POINT {
                        x: x.floor() as i32,
                        y: y.floor() as i32,
                    };
                    let hit = unsafe { WindowFromPoint(point) };
                    if !allowed.iter().any(|&app| owned_by(hit, app)) {
                        return Err("off_target_window: endpoint outside approved apps".into());
                    }
                }
            }
        }
        let mut gesture = drag::Drag::prepare(events, &self.held, front)?;
        let expanded = gesture.as_mut().map(|g| std::mem::take(&mut g.events));
        let events = expanded.as_deref().unwrap_or(events);
        let mut pending = destination;
        let mut skip_glided_move = destination.is_some();
        let mut checked = |batch: &[PlannedEvent], held: &Held| {
            if let Some(g) = &mut gesture {
                let result = check(batch, held).and_then(|_| g.check(batch)).and_then(|_| {
                    if matches!(batch, [PlannedEvent::MouseDown { .. } | PlannedEvent::MouseUp { .. }]) {
                        check(batch, held)?;
                    }
                    Ok(())
                });
                if result.is_err() {
                    g.cancel_explorer(held);
                }
                result?;
            } else {
                check(batch, held)?;
            }
            if let [PlannedEvent::MouseMove { .. }] = batch {
                if let Some(end) = pending.take() {
                    glide(end, || check(batch, held))?;
                }
            } else if let (Some(end), [PlannedEvent::MouseDown { .. }]) = (destination, batch) {
                if let Some(hit) = &click_hit {
                    hit.verify(end)?;
                    check(batch, held)?;
                }
                if cursor()? != end || mouse_busy() {
                    return Err("input: cursor or button state changed".into());
                }
            }
            Ok(())
        };
        let result = keys::drive_checked(
            events,
            screen,
            &layout_fn(layout),
            &mut self.held,
            &mut |records| {
                if skip_glided_move
                    && matches!(records,[Record::Mouse{flags,..}] if flags & keys::MOUSEEVENTF_MOVE != 0)
                {
                    skip_glided_move = false;
                    records.len()
                } else {
                    send(records)
                }
            },
            &mut sleep,
            &mut checked,
        );
        self.owner = (!self.held.is_empty()).then_some(owner);
        result?;
        if expanded.is_some() {
            check_stop(cancelled)?;
        }
        Ok("hid-events")
    }
}

impl Input for WinInput {
    fn name(&self) -> &'static str {
        "win32"
    }

    fn ensure_open(&self, target: TargetBinding, mode: Mode) -> Result<&'static str, String> {
        probe::check_input_access(target.pid)?;
        let top = top_window(target)?;
        if !owned_by(top, target) || (mode == Mode::Drive && !in_front(target)) {
            return Err("off_target_window".into());
        }
        Ok("app-running")
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        self.post_checked(events, mode, target, &mut || false)
    }

    fn post_checked(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<&'static str, String> {
        match mode {
            Mode::Background => {
                let target = target.ok_or("no_target_app")?;
                probe::check_input_access(target.pid)?;
                background(events, target, cancelled)
            }
            Mode::Drive => self.drive(events, target, cancelled),
            Mode::DryRun | Mode::Guide => Err("bad_command: nothing is posted in this mode".into()),
        }
    }

    fn held(&self) -> Vec<String> {
        self.held.names()
    }

    fn validate_held(&self) -> Result<(), String> {
        if self.owner.is_some_and(|owner| !owner.valid()) {
            return Err("off_target_window: focus or display changed while holding input".into());
        }
        Ok(())
    }

    fn release_all(&mut self) -> Result<Vec<String>, String> {
        self.release_with(keys::release_records)
    }

    fn let_go(&mut self) -> Result<Vec<String>, String> {
        if self.validate_held().is_ok() {
            self.release_with(keys::let_go_records)
        } else {
            // Never replay the old pointer position on a different foreground.
            self.release_all()
        }
    }
}

type Records = fn(&Held, keys::VirtualScreen, &dyn Fn(char) -> Option<i16>) -> Vec<keys::Record>;

impl WinInput {
    fn release_with(&mut self, records_for: Records) -> Result<Vec<String>, String> {
        if self.held.is_empty() {
            return Ok(Vec::new());
        }
        let names = self.held.names();
        let (screen, layout) = self
            .owner
            .map(|o| (o.screen, o.layout))
            .unwrap_or_else(screen_and_layout);
        let records = records_for(&self.held, screen, &layout_fn(layout));
        // Leave failed releases tracked for the session's final cleanup.
        if records.len() < names.len() || send(&records) < records.len() {
            return Err(format!("input: Windows blocked releasing {}", names.join(", ")));
        }
        self.held.clear();
        self.owner = None;
        Ok(names)
    }
}

#[cfg(test)]
mod motion_tests {
    use super::*;
    use powerdive_client_core::lines::Button;
    #[test]
    fn smooth_path_and_click_only() {
        use PlannedEvent::*;
        let a = POINT { x: -500, y: 100 };
        let b = POINT { x: 500, y: -100 };
        assert_eq!(interpolate(a, b, 0.0), a);
        assert_eq!(interpolate(a, b, 1.0), b);
        assert_eq!(interpolate(a, b, 0.5), POINT::default());
        assert!(interpolate(a, b, 0.25).x < -250);
        let mut plan = [
            MouseMove { x: 500.0, y: -100.0 },
            MouseDown { button: Button::Left },
            MouseUp { button: Button::Left },
        ];
        let mut held = Held::default();
        assert_eq!(click_point(&plan, &held), Some(b));
        held.apply(&plan[1]);
        assert_eq!(click_point(&plan, &held), None);
        plan[2] = MouseMove { x: 1.0, y: 2.0 };
        assert_eq!(click_point(&plan, &Held::default()), None);
    }
}
