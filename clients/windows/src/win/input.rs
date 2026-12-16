//! Input. Background mode: window messages posted to the bound target only
//! (the window under the point, or the target's focused window), checked
//! against the target's pid and start time; the pointer never moves.
//! Drive mode: SendInput records tagged with EVENT_TAG in dwExtraInfo,
//! refused while the user holds a modifier (keys the agent holds aside), kept
//! on the target's window in Private mode; what the agent holds is tracked
//! and released (`keys::drive`, `Input::release_all`).

use std::time::Duration;

use freefall_client_core::backend::Input;
use freefall_client_core::plan::{Held, PlannedEvent};
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;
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

impl WinInput {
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
        let identity = TargetBinding {
            pid,
            start_time: probe::start_time(pid).ok_or("off_target_window")?,
        };
        let (screen, layout) = screen_and_layout();
        let owner = HoldOwner {
            front,
            process: identity,
            screen,
            layout,
        };
        let mut check = |batch: &[PlannedEvent], held: &Held| {
            check_stop(cancelled)?;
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
            if !owner.valid() {
                return Err("off_target_window: foreground or layout changed".into());
            }
            check_stop(cancelled)
        };
        let result = keys::drive_checked(
            events,
            screen,
            &layout_fn(layout),
            &mut self.held,
            &mut send,
            &mut sleep,
            &mut check,
        );
        self.owner = (!self.held.is_empty()).then_some(owner);
        result?;
        Ok("hid-events")
    }
}

impl Input for WinInput {
    fn name(&self) -> &'static str {
        "win32"
    }

    fn ensure_open(&self, target: TargetBinding, mode: Mode) -> Result<&'static str, String> {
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
            Mode::Background => background(events, target.ok_or("no_target_app")?, cancelled),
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
