//! Local navigation, scoped to the current foreground window.
use powerdive_client_core::plan::PlannedEvent as Event;
use std::sync::atomic::{AtomicBool, Ordering};

fn plan(action: &str, amount: u32) -> Result<Vec<Event>, String> {
    let n = if amount == 0 { 3 } else { i64::from(amount.min(30)) };
    let digit;
    let keys: &[&str] = match action {
        "up" => return Ok(vec![Event::Scroll { dx: 0, dy: n }]),
        "down" => return Ok(vec![Event::Scroll { dx: 0, dy: -n }]),
        // The core uses positive dx for left, opposite to WM_MOUSEHWHEEL.
        "left" => return Ok(vec![Event::Scroll { dx: n, dy: 0 }]),
        "right" => return Ok(vec![Event::Scroll { dx: -n, dy: 0 }]),
        "next-tab" => &["control", "tab"],
        "previous-tab" => &["control", "shift", "tab"],
        "new-tab" => &["control", "t"],
        "reopen-tab" => &["control", "shift", "t"],
        "select-all" => &["control", "a"],
        "undo" => &["control", "z"],
        "redo" => &["control", "y"],
        "copy" => &["control", "c"],
        "paste" => &["control", "v"],
        "save" => &["control", "s"],
        "find" => &["control", "f"],
        "tab" if (1..=9).contains(&amount) => {
            digit = amount.to_string();
            &["control", &digit]
        }
        "back" => &["alt", "left"],
        "forward" => &["alt", "right"],
        "refresh" => &["f5"],
        "pageup" => &["pageup"],
        "pagedown" => &["pagedown"],
        "top" => &["control", "home"],
        "bottom" => &["control", "end"],
        _ => return Err("Unknown navigation command".into()),
    };
    Ok(keys
        .iter()
        .map(|k| Event::KeyDown { key: (*k).into() })
        .chain(keys.iter().rev().map(|k| Event::KeyUp { key: (*k).into() }))
        .collect())
}

pub fn navigate(action: &str, amount: u32, stop: &AtomicBool) -> Result<(), String> {
    if stop.load(Ordering::Acquire) {
        return Err("Stopped".into());
    }
    dispatch(plan(action, amount)?, action == "tab" || action.ends_with("-tab"), stop)
}

fn literal(text: &str) -> Result<Vec<Event>, String> {
    if text.trim().is_empty() || text.contains(['\u{2028}', '\u{2029}']) || text.chars().any(char::is_control) {
        return Err("Use one line of printable text.".into());
    }
    Ok(vec![Event::Unicode { text: text.into() }])
}

pub fn type_text(text: &str, stop: &AtomicBool) -> Result<(), String> {
    dispatch(literal(text)?, false, stop)
}

#[cfg(any(windows, test))]
fn browser(path: &str, class: &str) -> bool {
    if !matches!(class, "Chrome_WidgetWin_1" | "MozillaWindowClass") {
        return false;
    }
    matches!(
        path.rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase()
            .as_str(),
        "chrome.exe"
            | "msedge.exe"
            | "firefox.exe"
            | "brave.exe"
            | "opera.exe"
            | "vivaldi.exe"
            | "zen.exe"
            | "arc.exe"
            | "chromium.exe"
            | "librewolf.exe"
    )
}

fn dispatch(events: Vec<Event>, browser_only: bool, stop: &AtomicBool) -> Result<(), String> {
    #[cfg(windows)]
    {
        native::dispatch(events, browser_only, stop)
    }
    #[cfg(not(windows))]
    {
        let _ = (events, browser_only, stop);
        Err("Navigation requires Windows".into())
    }
}

#[cfg(windows)]
mod native {
    use super::*;
    use crate::{
        keys,
        win::{input::WinInput, probe},
    };
    use powerdive_client_core::{backend::Input, protocol::Mode};
    use windows::Win32::{
        Foundation::{HWND, POINT, RECT},
        UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    };

    fn under(front: HWND, p: POINT) -> bool {
        // SAFETY: both calls only query the current window tree.
        unsafe { GetAncestor(WindowFromPoint(p), GA_ROOT) == front }
    }

    fn wheel(front: HWND, mut events: Vec<Event>, cancelled: impl Fn() -> bool) -> Result<(), String> {
        let mut cursor = POINT::default();
        let mut r = RECT::default();
        // SAFETY: output buffers are local and system metrics are plain reads.
        let screen = unsafe {
            GetCursorPos(&mut cursor).map_err(|e| e.to_string())?;
            GetWindowRect(front, &mut r).map_err(|e| e.to_string())?;
            [
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            ]
        };
        let mut target = cursor;
        // Honor the hovered scroll pane. When hovering tabs or another app,
        // send the wheel over content and restore the cursor in the same batch.
        if cursor.y < r.top + ((r.bottom - r.top) / 5).min(120) || !under(front, cursor) {
            target = POINT {
                x: r.left + (r.right - r.left) / 2,
                y: r.top + (r.bottom - r.top) / 2,
            };
            let motion = |p: POINT| Event::MouseMove {
                x: p.x.into(),
                y: p.y.into(),
            };
            events.insert(0, motion(target));
            events.push(motion(cursor));
        }
        let mut inputs = Vec::new();
        for record in keys::records(&events, screen)? {
            let keys::Record::Mouse { dx, dy, data, flags } = record else {
                return Err("Expected a wheel event".into());
            };
            inputs.push(INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx,
                        dy,
                        mouseData: data as u32,
                        dwFlags: MOUSE_EVENT_FLAGS(flags),
                        time: 0,
                        dwExtraInfo: keys::EXTRA_INFO,
                    },
                },
            });
        }
        let mut now = POINT::default();
        // SAFETY: input records are initialized, and every handle is borrowed.
        unsafe {
            keys::modifier_guard(&|vk| GetAsyncKeyState(vk.into()) < 0, &[])?;
            GetCursorPos(&mut now).map_err(|e| e.to_string())?;
            if [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON]
                .iter()
                .any(|k| GetAsyncKeyState(k.0.into()) < 0)
                || now.x != cursor.x
                || now.y != cursor.y
                || !under(front, target)
                || cancelled()
            {
                return Err("Scrolling stopped. Keep the target window in front and release the mouse.".into());
            }
            if SendInput(&inputs, size_of::<INPUT>() as i32) as usize != inputs.len() {
                return Err("Windows blocked scrolling.".into());
            }
        }
        Ok(())
    }

    pub(super) fn dispatch(events: Vec<Event>, browser_only: bool, stop: &AtomicBool) -> Result<(), String> {
        // SAFETY: read-only foreground query.
        let front = unsafe { GetForegroundWindow() };
        let pid = probe::pid_of(front);
        if pid == 0 || pid == std::process::id() {
            return Err("Bring the app you want to navigate to the front.".into());
        }
        if browser_only {
            let mut buf = [0u16; 128];
            // SAFETY: the borrowed foreground handle is rechecked before injection.
            let len = unsafe { GetClassNameW(front, &mut buf) };
            let class = String::from_utf16_lossy(&buf[..len as usize]);
            if !probe::image_path(pid).is_some_and(|path| browser(&path, &class)) {
                return Err("Bring a supported browser to the front to use tab commands.".into());
            }
        }
        let mut cancelled = || {
            stop.load(Ordering::Acquire)
            // SAFETY: compare the borrowed handle and owner before input.
            || unsafe {GetForegroundWindow()} !=front || probe::pid_of(front)!=pid
        };
        if matches!(events.first(), Some(Event::Scroll { .. })) {
            return wheel(front, events, cancelled);
        }
        WinInput::default()
            .post_checked(&events, Mode::Drive, None, &mut cancelled)
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::{Record, records};

    #[test]
    fn native_wheel_sign_and_amount() {
        for (action, n, flags, data) in [
            ("up", 0, 0x800, 360),
            ("down", 1, 0x800, -120),
            ("left", 2, 0x1000, -240),
            ("right", u32::MAX, 0x1000, 3600),
        ] {
            let result = records(&plan(action, n).unwrap(), [0, 0, 1920, 1080]).unwrap();
            assert_eq!(
                result,
                vec![Record::Mouse {
                    dx: 0,
                    dy: 0,
                    flags,
                    data
                }]
            );
        }
    }

    #[test]
    fn balanced_navigation_shortcuts() {
        for (action, expected) in [
            ("next-tab", vec![0xA2, 9]),
            ("previous-tab", vec![0xA2, 0xA0, 9]),
            ("new-tab", vec![0xA2, 84]),
            ("reopen-tab", vec![0xA2, 0xA0, 84]),
            ("select-all", vec![0xA2, 65]),
            ("undo", vec![0xA2, 90]),
            ("redo", vec![0xA2, 89]),
            ("copy", vec![0xA2, 67]),
            ("paste", vec![0xA2, 86]),
            ("save", vec![0xA2, 83]),
            ("find", vec![0xA2, 70]),
            ("tab", vec![0xA2, 49]),
            ("back", vec![0xA4, 0x25]),
            ("forward", vec![0xA4, 0x27]),
            ("refresh", vec![0x74]),
            ("pageup", vec![0x21]),
            ("pagedown", vec![0x22]),
            ("top", vec![0xA2, 0x24]),
            ("bottom", vec![0xA2, 0x23]),
        ] {
            let result = records(&plan(action, 1).unwrap(), [0, 0, 1920, 1080]).unwrap();
            let actual: Vec<_> = result
                .iter()
                .map(|r| match r {
                    Record::Key { vk, flags, .. } => (*vk, flags & 2 != 0),
                    _ => panic!("unexpected non-key event"),
                })
                .collect();
            assert_eq!(
                actual,
                expected
                    .iter()
                    .map(|k| (*k, false))
                    .chain(expected.iter().rev().map(|k| (*k, true)))
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn tab_bounds_and_browser_names() {
        assert!(browser(r"C:\Apps\Chrome.EXE", "Chrome_WidgetWin_1"));
        assert!(!browser(r"C:\chrome.exe\editor.exe", "Chrome_WidgetWin_1"));
        assert!(!browser("fakefirefox.exe", "Chrome_WidgetWin_1"));
        assert!(!browser("chrome.exe", "#32770"));
        assert!(browser("firefox.exe", "MozillaWindowClass"));
        assert!(plan("tab", 0).is_err());
        assert!(plan("tab", 9).is_ok());
        assert!(plan("tab", 10).is_err());
    }

    #[test]
    fn literal_is_only_unicode() {
        let input = "Hi, 世界 😀!";
        assert!(matches!(&literal(input).unwrap()[..], [Event::Unicode { text }] if text == input));
        for bad in ["", "  ", "a\rb", "a\nb", "a\tb", "a\u{2028}b"] {
            assert!(literal(bad).is_err());
        }
    }

    #[test]
    fn stopped_or_unknown_commands_do_not_dispatch() {
        assert_eq!(navigate("down", 3, &AtomicBool::new(true)).unwrap_err(), "Stopped");
        assert!(plan("close", 1).is_err());
    }
}
