//! Native caption actions for direct local requests. Never synthesize a click
//! at a guessed location or fall back to closing a window on failure.
use super::Pointer;
use crate::{
    win::probe,
    winlist::{self, RawWindow},
};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::*},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Focus,
    Minimize,
    Maximize,
    Restore,
    Close,
}

impl Action {
    fn parse(verb: &str) -> Result<Self, String> {
        match verb {
            "focus" => Ok(Self::Focus),
            "minimize" | "minimise" => Ok(Self::Minimize),
            "maximize" | "maximise" => Ok(Self::Maximize),
            "restore" => Ok(Self::Restore),
            "close" => Ok(Self::Close),
            _ => Err("Unknown window action.".into()),
        }
    }

    fn caption(self) -> (&'static str, i32) {
        match self {
            Self::Focus => ("Switching to", 0),
            Self::Minimize => ("Minimizing", 115),
            Self::Maximize => ("Maximizing", 69),
            Self::Restore => ("Restoring", 69),
            Self::Close => ("Closing", 23),
        }
    }

    fn post(self, hwnd: HWND) -> Result<(), String> {
        let (message, param) = match self {
            Self::Focus => {
                // SAFETY: caller revalidated the exact window and its process.
                unsafe {
                    if IsIconic(hwnd).as_bool() {
                        let _ = ShowWindowAsync(hwnd, SW_RESTORE);
                    }
                    let _ = SetForegroundWindow(hwnd);
                }
                return Ok(());
            }
            Self::Minimize => (WM_SYSCOMMAND, SC_MINIMIZE),
            Self::Maximize => (WM_SYSCOMMAND, SC_MAXIMIZE),
            Self::Restore => (WM_SYSCOMMAND, SC_RESTORE),
            Self::Close => (WM_CLOSE, 0),
        };
        // SAFETY: caller rechecks process identity. Neither message carries pointers.
        unsafe { PostMessageW(Some(hwnd), message, WPARAM(param as usize), LPARAM(0)) }
            .map_err(|_| "Windows refused the window request.".to_owned())
    }

    fn complete(self, iconic: bool, zoomed: bool, was_iconic: bool) -> bool {
        match self {
            Self::Minimize => iconic,
            Self::Maximize => !iconic && zoomed,
            // Windows can restore a minimized window back to its maximized state.
            Self::Restore => !iconic && (was_iconic || !zoomed),
            Self::Close | Self::Focus => false,
        }
    }
}

fn key(name: &str) -> String {
    let lowered = name.trim().to_lowercase();
    let compact = lowered.trim_end_matches(".exe").replace([' ', '-', '.'], "");
    match compact.as_str() {
        "t3code(nightly)" | "t3codenightly" | "tthreecode" | "teethreecode" | "tee3code" => "t3code",
        "obs" | "obsstudio" | "obesis" => "obs64",
        "googlechrome" => "chrome",
        "edge" | "microsoftedge" => "msedge",
        "mozillafirefox" => "firefox",
        "zenbrowser" => "zen",
        "vscode" | "visualstudiocode" => "code",
        "paint" => "mspaint",
        "calculator" | "calc" => "calculatorapp",
        "fileexplorer" | "windowsexplorer" => "explorer",
        "settings" | "windowssettings" => "systemsettings",
        "word" | "microsoftword" => "winword",
        "powerpoint" | "microsoftpowerpoint" => "powerpnt",
        "microsoftexcel" => "excel",
        "terminal" => "windowsterminal",
        "taskmanager" => "taskmgr",
        _ => return compact,
    }
    .to_owned()
}

fn allowed(image: &str, class: &str) -> bool {
    match image {
        "explorer" => matches!(class, "CabinetWClass" | "ExploreWClass"),
        "shellexperiencehost"
        | "startmenuexperiencehost"
        | "applicationframehost"
        | "searchhost"
        | "searchapp"
        | "dwm"
        | "lockapp" => false,
        _ => !image.is_empty(),
    }
}

// "Restore it" follows the window just minimized even though foreground has changed.
#[derive(Clone, Copy)]
struct Minimized {
    hwnd: isize,
    pid: u32,
    start: u64,
    when: Instant,
}
static LAST_MINIMIZED: std::sync::Mutex<Option<Minimized>> = std::sync::Mutex::new(None);

struct Target {
    window: RawWindow,
    pid: u32,
    start: u64,
    label: String,
}

fn select(mut matches: Vec<Target>, action: Action, front: isize) -> Result<(Target, bool), String> {
    if matches.len() == 1 {
        return Ok((matches.remove(0), false));
    }
    if matches.is_empty() {
        return Err("No matching app window found.".into());
    }
    if action != Action::Close {
        if action == Action::Restore {
            let mut minimized = matches.iter().enumerate().filter(|(_, t)| t.window.iconic);
            if let Some((index, _)) = minimized.next()
                && minimized.next().is_none()
            {
                return Ok((matches.remove(index), false));
            }
        } else if let Some(index) = matches.iter().position(|t| t.window.hwnd == front) {
            return Ok((matches.remove(index), true));
        }
    }
    Err("Multiple windows match. Focus the one you want and say the command with “this window”.".into())
}

/// An empty name explicitly targets the foreground window. Named requests
/// match process names only, so text in a web page cannot impersonate an app.
pub fn window_action(action: &str, name: &str, pointer: Option<&Pointer>, stop: &AtomicBool) -> Result<(), String> {
    let recent = if action == "restore-last" {
        LAST_MINIMIZED
            .lock()
            .unwrap()
            .filter(|m| m.when.elapsed() < Duration::from_secs(120))
    } else {
        None
    };
    let action = Action::parse(if action == "restore-last" { "restore" } else { action })?;
    let check_stop = || {
        if stop.load(Ordering::Acquire) {
            Err("Stopped".to_string())
        } else {
            Ok(())
        }
    };
    check_stop()?;
    let current = name.is_empty() && recent.is_none();
    let wanted = key(name);
    if !current && recent.is_none() && wanted.is_empty() {
        return Err("Name a window.".into());
    }
    // SAFETY: foreground handles are borrowed and revalidated before use.
    let foreground = || unsafe { GetForegroundWindow().0 as isize };
    let front = foreground();
    let mut matches = Vec::new();
    for w in probe::raw_windows() {
        if recent.is_some_and(|m| m.hwnd != w.hwnd || !w.iconic)
            || (current && front != w.hwnd)
            || !w.visible
            || w.tool
            || w.cloaked
            || w.pid == std::process::id()
        {
            continue;
        }
        let (pid, _) = winlist::owner(&w);
        let Some(start) = probe::start_time(pid) else { continue };
        let Some(image) = probe::image_path(pid) else { continue };
        let Some(stem) = Path::new(&image).file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let actual = key(stem);
        let named = recent.map_or(current || actual == wanted, |m| m.pid == pid && m.start == start);
        if allowed(&actual, &w.class) && named {
            matches.push(Target {
                window: w,
                pid,
                start,
                label: stem.to_owned(),
            });
        }
    }
    let (t, focused) = select(matches, action, front)?;
    let hwnd = probe::hwnd(t.window.hwnd);
    // SAFETY: these calls only query HWND state.
    let state = || unsafe { (IsIconic(hwnd).as_bool(), IsZoomed(hwnd).as_bool()) };
    let (iconic, zoomed) = state();
    if action.complete(iconic, zoomed, iconic) {
        return Ok(());
    }
    if let Some(p) = pointer {
        let (verb, offset) = action.caption();
        let label = format!("{verb} {}", t.label);
        if t.window.on_screen() {
            // SAFETY: visual cue only. Windows handles the command directly.
            let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as i32;
            let [left, top, right, _] = t.window.extended_bounds;
            p.point(&label, [(right - offset * dpi / 96).max(left), top + 16 * dpi / 96]);
        } else {
            p.say(&label);
        }
    }
    if ((current || focused) && front != foreground())
        || probe::pid_of(hwnd) != t.window.pid
        || probe::owner_of(hwnd).0 != t.pid
        || probe::start_time(t.pid) != Some(t.start)
        || state() != (iconic, zoomed)
    {
        return Err("The window changed. Try again.".into());
    }
    check_stop()?;
    action.post(hwnd)?;
    for _ in 0..40 {
        // SAFETY: query visibility on the original handle only.
        if probe::pid_of(hwnd) != t.window.pid || !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return if action == Action::Close {
                Ok(())
            } else {
                Err("The app hid its window.".into())
            };
        }
        let (now_iconic, now_zoomed) = state();
        if action == Action::Focus && !now_iconic && foreground() == t.window.hwnd {
            return Ok(());
        }
        if action.complete(now_iconic, now_zoomed, iconic) {
            let mut last = LAST_MINIMIZED.lock().unwrap();
            if action == Action::Minimize {
                *last = Some(Minimized {
                    hwnd: t.window.hwnd,
                    pid: t.pid,
                    start: t.start,
                    when: Instant::now(),
                });
            } else if last.is_some_and(|m| m.hwnd == t.window.hwnd) {
                *last = None;
            }
            return Ok(());
        }
        check_stop()?;
        thread::sleep(Duration::from_millis(25));
    }
    Err(if action == Action::Close {
        "The window is still open. Check for a save or exit prompt."
    } else {
        "The app did not change window state."
    }
    .into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::core::w;

    fn target(hwnd: isize, iconic: bool) -> Target {
        Target {
            window: RawWindow {
                hwnd,
                iconic,
                ..Default::default()
            },
            pid: 1,
            start: 1,
            label: "Editor".into(),
        }
    }

    #[test]
    fn disambiguate_only_when_the_window_is_identifiable() {
        let same_app = || vec![target(1, false), target(2, false)];
        assert!(select(same_app(), Action::Close, 2).is_err());
        assert!(select(same_app(), Action::Minimize, 3).is_err());
        let (chosen, requires_focus) = select(same_app(), Action::Minimize, 2).unwrap();
        assert_eq!(chosen.window.hwnd, 2);
        assert!(requires_focus);
        let (chosen, _) = select(vec![target(1, false), target(2, true)], Action::Restore, 1).unwrap();
        assert_eq!(chosen.window.hwnd, 2);
        assert!(select(vec![target(1, true), target(2, true)], Action::Restore, 0).is_err());
    }

    #[test]
    fn app_aliases_exclude_shell_and_desktop() {
        for (name, exe) in [
            ("T Three Code", "T3 Code (Nightly).exe"),
            ("VS Code", "Code.exe"),
            ("Google Chrome", "chrome.exe"),
            ("Edge", "msedge.exe"),
            ("Paint", "mspaint.exe"),
            ("File Explorer", "explorer.exe"),
            ("Calculator", "CalculatorApp.exe"),
        ] {
            assert_eq!(key(name), key(exe));
        }
        assert!(allowed("explorer", "CabinetWClass"));
        assert!(!allowed("explorer", "Shell_TrayWnd"));
        assert!(!allowed("explorer", "Progman"));
        assert!(!allowed("applicationframehost", "ApplicationFrameWindow"));
        assert!(Action::parse("minimize or close").is_err());
        assert!(Action::parse("").is_err());
        assert!(Action::Restore.complete(false, true, true));
        assert!(!Action::Restore.complete(false, true, false));
        assert!(!Action::Minimize.complete(false, false, false));
    }

    #[test]
    fn native_caption_messages_change_state_without_closing() {
        // SAFETY: construct a child of a hidden parent, on this test's own
        // thread. No window is visible or activated on the user's desktop.
        unsafe {
            let parent = CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("Parent"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                600,
                400,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let child = CreateWindowExW(
                WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("Child"),
                WS_CHILD | WS_VISIBLE | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_MAXIMIZEBOX,
                0,
                0,
                320,
                180,
                Some(parent),
                None,
                None,
                None,
            )
            .unwrap();
            assert!(!IsWindowVisible(child).as_bool());
            for (verb, expected, iconic, zoomed) in [
                ("minimize", SC_MINIMIZE, true, false),
                ("restore", SC_RESTORE, false, false),
                ("maximize", SC_MAXIMIZE, false, true),
                ("restore", SC_RESTORE, false, false),
            ] {
                let action = Action::parse(verb).unwrap();
                action.post(child).unwrap();
                let mut msg = MSG::default();
                assert!(PeekMessageW(&mut msg, Some(child), WM_SYSCOMMAND, WM_SYSCOMMAND, PM_REMOVE).as_bool());
                assert_eq!(msg.wParam.0, expected as usize);
                DispatchMessageW(&msg);
                assert!(IsWindow(Some(child)).as_bool());
                assert_eq!(IsIconic(child).as_bool(), iconic, "{verb}");
                assert_eq!(IsZoomed(child).as_bool(), zoomed, "{verb}");
                assert!(!PeekMessageW(&mut msg, Some(child), WM_CLOSE, WM_CLOSE, PM_REMOVE).as_bool());
            }
            Action::Close.post(child).unwrap();
            let mut msg = MSG::default();
            assert!(PeekMessageW(&mut msg, Some(child), WM_CLOSE, WM_CLOSE, PM_REMOVE).as_bool());
            DispatchMessageW(&msg);
            assert!(!IsWindow(Some(child)).as_bool());
            DestroyWindow(parent).unwrap();
        }
    }
}
