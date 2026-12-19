//! Local activation of a control in the current foreground window. Never send
//! input to a guessed screen coordinate. Use a live UIA pattern after hit testing.
#![cfg(windows)]

use crate::win::input::{cursor, glide, mouse_busy};
use crate::{desktop::Pointer, win::probe};
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(test)]
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::{HWND, POINT, RECT},
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoUninitialize},
    UI::{
        Accessibility::*,
        WindowsAndMessaging::{GetForegroundWindow, GetWindowRect, GetWindowTextW, IsIconic},
    },
};

const STALE: &str = "The window or control changed. Please try again.";
const MISSING: &str = "No visible matching control found.";
const UNCERTAIN: &str = "Windows could not confirm activation. Check the app before trying again.";

fn fold(name: &str) -> String {
    name.to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && !matches!(c, '+' | '#' | '&'))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

// Entries are in visual reading order. A specific name must agree with a
// requested position or identify one unique control on its own.
fn select(names: &[String], ordinal: Option<usize>, name: &str) -> Result<usize, &'static str> {
    let index = ordinal.and_then(|n| n.checked_sub(1));
    if ordinal == Some(0) {
        return Err("Choose a number starting at one.");
    }
    if name.trim().is_empty() {
        if let Some(i) = index {
            return (i < names.len()).then_some(i).ok_or(MISSING);
        }
        return match names.len() {
            0 => Err(MISSING),
            1 => Ok(0),
            _ => Err("Which one? Say its name or number."),
        };
    }
    let key = fold(name);
    let phrase = format!(" {key} ");
    let mut exact = vec![];
    let mut contains = vec![];
    for (i, candidate) in names.iter().enumerate() {
        let s = fold(candidate);
        if candidate.trim().eq_ignore_ascii_case(name.trim()) || (!key.is_empty() && s == key) {
            exact.push(i);
        } else if !key.is_empty() && format!(" {s} ").contains(&phrase) {
            contains.push(i);
        }
    }
    let choices = if exact.is_empty() { contains } else { exact };
    match choices.as_slice() {
        [] => Err(MISSING),
        [i] => Ok(*i),
        _ => index
            .filter(|i| choices.contains(i))
            .ok_or("Several controls match. Say a more specific name or number."),
    }
}

fn clip(a: RECT, b: RECT) -> Option<RECT> {
    let r = RECT {
        left: a.left.max(b.left),
        top: a.top.max(b.top),
        right: a.right.min(b.right),
        bottom: a.bottom.min(b.bottom),
    };
    (r.right.saturating_sub(r.left) >= 3 && r.bottom.saturating_sub(r.top) >= 3).then_some(r)
}

fn center(r: RECT) -> POINT {
    POINT {
        x: ((i64::from(r.left) + i64::from(r.right)) / 2) as i32,
        y: ((i64::from(r.top) + i64::from(r.bottom)) / 2) as i32,
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: balanced with the successful MTA initialization in inspect.
        unsafe { CoUninitialize() }
    }
}

struct Target {
    element: IUIAutomationElement,
    bounds: RECT,
    visible: RECT,
    name: String,
}

fn check_window(hwnd: HWND, pid: u32, stop: &AtomicBool) -> Result<RECT, String> {
    if stop.load(Ordering::Acquire) {
        return Err("Stopped".into());
    }
    let mut bounds = RECT::default();
    // SAFETY: only query window state and write into a stack RECT.
    unsafe {
        if hwnd.is_invalid()
            || GetForegroundWindow() != hwnd
            || IsIconic(hwnd).as_bool()
            || pid == 0
            || probe::pid_of(hwnd) != pid
            || GetWindowRect(hwnd, &mut bounds).is_err()
        {
            return Err(STALE.into());
        }
    }
    Ok(bounds)
}

fn scan(
    uia: &IUIAutomation2,
    root: &IUIAutomationElement,
    condition: &IUIAutomationCondition,
    viewport: RECT,
    stop: &AtomicBool,
) -> windows::core::Result<Vec<Target>> {
    let mut targets = Vec::new();
    // SAFETY: cache and elements remain in this apartment. Only read control
    // labels and bounds. No input values or password strings are used.
    unsafe {
        let cache = uia.CreateCacheRequest()?;
        for id in [
            UIA_BoundingRectanglePropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_IsEnabledPropertyId,
            UIA_IsPasswordPropertyId,
            UIA_NamePropertyId,
        ] {
            cache.AddProperty(id)?;
        }
        let nodes = root.FindAllBuildCache(TreeScope_Descendants, condition, &cache)?;
        let count = nodes.Length()?;
        if count > 5000 {
            return Ok(vec![]);
        }
        for i in 0..count {
            if stop.load(Ordering::Acquire) {
                return Ok(vec![]);
            }
            let e = nodes.GetElement(i)?;
            if !e.CachedIsEnabled().is_ok_and(|v| v.as_bool())
                || !e.CachedIsOffscreen().is_ok_and(|v| !v.as_bool())
                || !e.CachedIsPassword().is_ok_and(|v| !v.as_bool())
            {
                continue;
            }
            let Ok(bounds) = e.CachedBoundingRectangle() else {
                continue;
            };
            let Some(visible) = clip(bounds, viewport) else {
                continue;
            };
            let Ok(label) = e.CachedName() else { continue };
            targets.push(Target {
                bounds,
                visible,
                name: label.to_string(),
                element: e,
            });
        }
    }
    Ok(targets)
}

fn candidates(
    uia: &IUIAutomation2,
    hwnd: HWND,
    mut viewport: RECT,
    kind: &str,
    prefer_results: bool,
    stop: &AtomicBool,
) -> windows::core::Result<Vec<Target>> {
    // SAFETY: UIA elements and their conditions belong to this apartment.
    unsafe {
        let mut root = uia.ElementFromHandle(hwnd)?;
        let by_type = |id: UIA_CONTROLTYPE_ID| uia.CreatePropertyCondition(UIA_ControlTypePropertyId, &id.0.into());
        if kind != "button" {
            // Browser toolbar and bookmarks are outside the page document.
            let documents = scan(uia, &root, &by_type(UIA_DocumentControlTypeId)?, viewport, stop)?;
            if let Some(doc) = documents.into_iter().max_by_key(|doc| {
                let v = doc.visible;
                (v.right as i64 - v.left as i64) * (v.bottom as i64 - v.top as i64)
            }) {
                root = doc.element;
                viewport = doc.visible;
            }
        }
        let ty = if kind == "button" {
            UIA_ButtonControlTypeId
        } else {
            UIA_HyperlinkControlTypeId
        };
        let mut choices = scan(uia, &root, &by_type(ty)?, viewport, stop)?;
        if kind == "result" || prefer_results {
            // Search pages include navigation, filters and account links.
            // Count linked result headings, including headings nested in links.
            let h2 = uia.CreatePropertyCondition(UIA_HeadingLevelPropertyId, &HeadingLevel2.0.into())?;
            let h3 = uia.CreatePropertyCondition(UIA_HeadingLevelPropertyId, &HeadingLevel3.0.into())?;
            let headings = scan(uia, &root, &uia.CreateOrCondition(&h2, &h3)?, viewport, stop)?;
            let linked = |link: &Target| headings.iter().any(|h| clip(link.visible, h.visible).is_some());
            // Without identifiable result headings a numbered search-page
            // click must fall back to vision, never a toolbar or filter link.
            choices.retain(linked);
        }
        choices.sort_by_key(|item| (item.visible.top, item.visible.left));
        choices.dedup_by(|a, b| a.visible == b.visible && a.name == b.name);
        Ok(choices)
    }
}

fn verify(uia: &IUIAutomation2, target: &Target, p: POINT) -> windows::core::Result<bool> {
    let e = &target.element;
    // SAFETY: the live pattern must belong to the same visible, enabled
    // non-password element, with no other UI covering the chosen point.
    unsafe {
        if e.CurrentIsOffscreen()?.as_bool()
            || !e.CurrentIsEnabled()?.as_bool()
            || e.CurrentIsPassword()?.as_bool()
            || e.CurrentBoundingRectangle()? != target.bounds
            || e.CurrentName()? != target.name.as_str()
        {
            return Ok(false);
        }
        let mut hit = uia.ElementFromPoint(p)?;
        let walker = uia.RawViewWalker()?;
        for _ in 0..12 {
            if uia.CompareElements(e, &hit)?.as_bool() {
                return Ok(true);
            }
            hit = walker.GetParentElement(&hit)?;
        }
        Ok(false)
    }
}

fn search_page(title: &str) -> bool {
    let title = format!(" {} ", fold(title));
    [
        " google search ",
        " search results ",
        " search bing ",
        " bing search ",
        " at duckduckgo ",
        " yahoo search ",
    ]
    .iter()
    .any(|marker| title.contains(marker))
}

fn inspect<T>(
    kind: &str,
    numbered: bool,
    stop: &AtomicBool,
    action: impl FnOnce(&IUIAutomation2, HWND, u32, RECT, &str, &[Target]) -> Result<T, String>,
) -> Result<T, String> {
    // SAFETY: the handle is borrowed and revalidated before activation.
    let hwnd = unsafe { GetForegroundWindow() };
    let pid = probe::pid_of(hwnd);
    if pid == std::process::id() {
        return Err("Bring the target window forward first.".into());
    }
    let bounds = check_window(hwnd, pid, stop)?;
    let _com = crate::win::init()?;
    let _apartment = Apartment;
    // SAFETY: all COM objects stay on the initializing thread and drop before it exits.
    let uia: IUIAutomation2 = unsafe {
        let uia: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).map_err(|_| MISSING)?;
        uia.SetConnectionTimeout(600).map_err(|_| MISSING)?;
        uia.SetTransactionTimeout(800).map_err(|_| MISSING)?;
        uia
    };
    let mut buffer = [0u16; 1024];
    // SAFETY: read only the foreground window caption into a bounded buffer.
    let len = unsafe { GetWindowTextW(hwnd, &mut buffer) };
    let title = String::from_utf16_lossy(&buffer[..len as usize]);
    let prefer_results = kind == "link" && numbered && search_page(&title);
    let choices = candidates(&uia, hwnd, bounds, kind, prefer_results, stop).map_err(|_| MISSING)?;
    if check_window(hwnd, pid, stop)? != bounds {
        return Err(STALE.into());
    }
    action(&uia, hwnd, pid, bounds, &title, &choices)
}

fn summary<'a>(title: &str, links: impl Iterator<Item = &'a str>) -> String {
    let label = |text: &str| {
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(240)
            .collect::<String>()
    };
    let mut lines = vec![format!("Foreground: {}", label(title))];
    for (i, link) in links.take(50).enumerate() {
        let name = label(link);
        lines.push(format!(
            "{}. {}",
            i + 1,
            if name.is_empty() { "(unnamed link)" } else { &name }
        ));
    }
    if lines.len() == 1 {
        lines.push("No visible links.".into());
    }
    lines.join("\n")
}

pub fn describe(scene: bool, stop: &AtomicBool) -> Result<String, String> {
    inspect("link", true, stop, |uia, hwnd, pid, bounds, title, choices| {
        let mut text = summary(title, choices.iter().map(|item| item.name.as_str()));
        if scene {
            // Only describe interactive controls. Never read edit field values.
            let buttons = candidates(uia, hwnd, bounds, "button", false, stop).map_err(|_| MISSING)?;
            if check_window(hwnd, pid, stop)? != bounds {
                return Err(STALE.into());
            }
            let labels = buttons
                .iter()
                .map(|b| b.name.trim())
                .filter(|s| !s.is_empty())
                .take(12)
                .map(|s| s.chars().take(80).collect::<String>())
                .collect::<Vec<_>>();
            if !labels.is_empty() {
                text.push_str(&format!("\nButtons: {}", labels.join(", ")));
            }
        } else if choices.is_empty() {
            return Err("No visible links were exposed by this app.".into());
        }
        Ok(text)
    })
}

fn click_point(hwnd: HWND, pid: u32, p: POINT, stop: &AtomicBool) -> Result<(), String> {
    use powerdive_client_core::{
        backend::Input, lines::Button, plan::PlannedEvent::*, privacy::TargetBinding, protocol::Mode,
    };
    let binding = TargetBinding {
        pid,
        start_time: probe::start_time(pid).ok_or(STALE)?,
    };
    let mut input = crate::win::input::WinInput::default();
    let mut cancel = || check_window(hwnd, pid, stop).is_err() || cursor().ok() != Some(p);
    if mouse_busy() {
        return Err("Release the mouse first.".into());
    }
    let events = [MouseDown { button: Button::Left }, MouseUp { button: Button::Left }];
    let result = input.post_checked(&events, Mode::Drive, Some(binding), &mut cancel);
    if result.is_err() {
        let _ = input.release_all();
    }
    result.map(|_| ()).map_err(|_| UNCERTAIN.to_owned())
}

pub fn click(
    kind: &str,
    ordinal: Option<usize>,
    name: &str,
    pointer: Option<&Pointer>,
    stop: &AtomicBool,
) -> Result<(), String> {
    if !matches!(kind, "link" | "button" | "result") {
        return Err("Choose a link, result or button.".into());
    }
    inspect(
        kind,
        ordinal.is_some() || name.trim().is_empty(),
        stop,
        |uia, hwnd, pid, bounds, _, choices| {
            let names = choices.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
            let index = select(&names, ordinal, name)?;
            let target = &choices[index];
            let p = center(target.visible);
            let e = &target.element;
            if let Some(pointer) = pointer {
                pointer.point(&format!("Clicking {kind} {}", index + 1), [p.x, p.y]);
            }
            if !verify(uia, target, p).unwrap_or(false) {
                return Err(STALE.into());
            }
            glide(p, || {
                if check_window(hwnd, pid, stop)? != bounds {
                    return Err(STALE.into());
                }
                Ok(())
            })?;
            // SAFETY: verify the selected element immediately before calling its
            // activation pattern. Never retry an invocation that may have succeeded.
            unsafe {
                let invoke = e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId);
                let legacy = if invoke.is_err() {
                    e.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
                        .ok()
                } else {
                    None
                };
                if !verify(uia, target, p).unwrap_or(false)
                    || check_window(hwnd, pid, stop)? != bounds
                    || cursor()? != p
                    || mouse_busy()
                {
                    return Err(STALE.into());
                }
                match (invoke, legacy) {
                    (Ok(pattern), _) => pattern.Invoke(),
                    (_, Some(pattern)) => pattern.DoDefaultAction(),
                    // A visible control may expose no activation pattern. Send
                    // one checked click only when no invocation has been tried.
                    _ => return click_point(hwnd, pid, p, stop),
                }
                .map_err(|_| UNCERTAIN.to_owned())
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn search_titles() {
        assert!(search_page("rust - Google Search - Chrome"));
        assert!(search_page("rust - Search - Bing - Edge"));
        assert!(search_page("rust at DuckDuckGo"));
        assert!(!search_page("Searching for Rust - Docs"));
    }

    #[test]
    fn description_preserves_positions_and_flattens_labels() {
        assert_eq!(
            summary("Page", ["One\nline", "", "Three"].into_iter()),
            "Foreground: Page\n1. One line\n2. (unnamed link)\n3. Three"
        );
        assert_eq!(
            summary("Page", std::iter::empty()),
            "Foreground: Page\nNo visible links."
        );
        assert!(MISSING.starts_with("No visible"));
    }

    #[test]
    fn one_based_positions_and_named_links() {
        let names = ["Play", "Play Tetris online!", "Playground"].map(str::to_owned);
        assert_eq!(select(&names, Some(2), ""), Ok(1));
        assert_eq!(select(&names, None, "TETRIS"), Ok(1));
        assert_eq!(select(&names, None, "play"), Ok(0));
        assert_eq!(select(&names, None, "ground"), Err(MISSING));
        assert!(select(&names, Some(0), "").is_err());
        assert!(select(&names, Some(4), "").is_err());
    }
    #[test]
    fn duplicates_require_disambiguation() {
        let names = ["Play Tetris", "Play Solitaire", "Play Tetris"].map(str::to_owned);
        assert!(select(&names, None, "Tetris").is_err());
        assert!(select(&names, Some(2), "Tetris").is_err());
        assert_eq!(select(&names, Some(3), "Tetris"), Ok(2));
        assert!(select(&names, None, "").is_err());
    }
    #[test]
    fn clipping_handles_negative_monitors_and_hidden_items() {
        let viewport = RECT {
            left: -900,
            right: -100,
            top: 20,
            bottom: 700,
        };
        let link = RECT {
            left: -950,
            right: -700,
            top: 10,
            bottom: 60,
        };
        assert_eq!(center(clip(link, viewport).unwrap()), POINT { x: -800, y: 40 });
        assert!(clip(RECT { bottom: 21, ..link }, viewport).is_none());
    }
}

#[cfg(test)]
mod native_fixture {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use windows::{
        Win32::{
            Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM},
            System::LibraryLoader::GetModuleHandleW,
            UI::WindowsAndMessaging::*,
        },
        core::w,
    };
    static ACTIVATED: AtomicUsize = AtomicUsize::new(0);
    extern "system" fn parent_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        if msg == WM_COMMAND && w.0 >> 16 == 0 {
            ACTIVATED.store(w.0 & 0xffff, Ordering::Release);
            return LRESULT(0);
        }
        // SAFETY: the fixture delegates all non-command messages to Windows.
        unsafe { DefWindowProcW(hwnd, msg, w, l) }
    }

    #[test]
    fn second_control_invokes_tetris_only() {
        // Exercise real UIA providers on a hidden parent. The production
        // visibility and hit checks are covered separately by geometry tests.
        let (send, recv) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            // SAFETY: all window resources are local to this message thread.
            unsafe {
                let instance = HINSTANCE(GetModuleHandleW(None).unwrap().0);
                let class = w!("Powerdive.Hidden.ActionFixture");
                assert_ne!(
                    RegisterClassW(&WNDCLASSW {
                        lpfnWndProc: Some(parent_proc),
                        hInstance: instance,
                        lpszClassName: class,
                        ..Default::default()
                    }),
                    0
                );
                let parent = CreateWindowExW(
                    WS_EX_NOACTIVATE,
                    class,
                    w!("Games"),
                    WS_OVERLAPPEDWINDOW,
                    0,
                    0,
                    500,
                    400,
                    None,
                    None,
                    Some(instance),
                    None,
                )
                .unwrap();
                let mut children = vec![];
                for (i, title) in [w!("Chess"), w!("Tetris"), w!("Solitaire")].into_iter().enumerate() {
                    let child = CreateWindowExW(
                        WS_EX_NOACTIVATE,
                        w!("BUTTON"),
                        title,
                        WS_CHILD | WS_VISIBLE,
                        10,
                        10 + i as i32 * 50,
                        130,
                        36,
                        Some(parent),
                        Some(HMENU((i + 1) as *mut _)),
                        Some(instance),
                        None,
                    )
                    .unwrap();
                    assert!(!IsWindowVisible(child).as_bool());
                    children.push(child.0 as isize);
                }
                send.send(children).unwrap();
                let until = Instant::now() + Duration::from_secs(6);
                while ACTIVATED.load(Ordering::Acquire) == 0 && Instant::now() < until {
                    let mut msg = MSG::default();
                    while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&msg);
                    }
                    std::thread::sleep(Duration::from_millis(4));
                }
                DestroyWindow(parent).unwrap();
                UnregisterClassW(class, Some(instance)).unwrap();
            }
        });
        let handles = recv.recv_timeout(Duration::from_secs(3)).unwrap();
        let _com = crate::win::init().unwrap();
        let _apartment = Apartment;
        // SAFETY: only the fixture's own three controls, no real desktop input.
        unsafe {
            let uia: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).unwrap();
            let controls = handles
                .into_iter()
                .map(|h| uia.ElementFromHandle(probe::hwnd(h)).unwrap())
                .collect::<Vec<_>>();
            let names = controls
                .iter()
                .map(|e| e.CurrentName().unwrap().to_string())
                .collect::<Vec<_>>();
            let index = select(&names, Some(2), "").unwrap();
            assert_eq!(names[index], "Tetris");
            let pattern = controls[index]
                .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                .unwrap();
            pattern.Invoke().unwrap();
        }
        worker.join().unwrap();
        assert_eq!(ACTIVATED.load(Ordering::Acquire), 2);
    }
}
