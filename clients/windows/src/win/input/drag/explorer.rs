//! Explorer reuses the same view HWND when rows change. Keep the UIA
//! identity and display name local to this gesture, never in diagnostics.
use super::{Hit, POINT, RECT};
use std::time::{Duration, Instant};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetParent};
use windows::core::BSTR;

const UNAVAILABLE: &str = "off_target_window: cannot verify Explorer item";

fn class(window: windows::Win32::Foundation::HWND) -> Result<String, String> {
    let mut buf = [0; 256];
    // SAFETY: bounded output buffer, stale handles fail closed.
    let n = unsafe { GetClassNameW(window, &mut buf) };
    if n <= 0 {
        return Err(UNAVAILABLE.into());
    }
    Ok(String::from_utf16_lossy(&buf[..n as usize]))
}

fn shell_root(name: &str) -> bool {
    matches!(name, "CabinetWClass" | "ExploreWClass" | "Progman" | "WorkerW")
}

fn file_view(source: &Hit, destination: &Hit) -> Result<bool, String> {
    if source.root == destination.root || !shell_root(&class(source.root)?) {
        return Ok(false);
    }
    // Restrict this to the shell view. Explorer's tabs, address bar,
    // title bar and the taskbar also support ordinary pointer drags.
    let mut window = source.window;
    for _ in 0..32 {
        if window == source.root {
            return Ok(false);
        }
        if class(window)? == "SHELLDLL_DefView" {
            return Ok(true);
        }
        // SAFETY: only follow parents up to the pinned root.
        window = unsafe { GetParent(window) }.map_err(|_| UNAVAILABLE)?;
    }
    Err(UNAVAILABLE.into())
}

#[derive(PartialEq)]
struct Snapshot {
    name: BSTR,
    bounds: RECT,
    kind: UIA_CONTROLTYPE_ID,
}

impl Snapshot {
    fn valid(&self, point: POINT) -> bool {
        (self.kind == UIA_ListItemControlTypeId || self.kind == UIA_DataItemControlTypeId)
            && !self.name.is_empty()
            && (self.bounds.left..self.bounds.right).contains(&point.x)
            && (self.bounds.top..self.bounds.bottom).contains(&point.y)
    }
}

pub(super) struct Source {
    uia: IUIAutomation2,
    element: IUIAutomationElement,
    snapshot: Snapshot,
}

fn item(
    uia: &IUIAutomation2,
    pid: u32,
    point: POINT,
) -> windows::core::Result<Option<(IUIAutomationElement, Snapshot)>> {
    let deadline = Instant::now() + Duration::from_millis(350);
    // SAFETY: session MTA, read-only cache queries. Text and icon children
    // may be hit first. Never enumerate siblings or the whole folder.
    unsafe {
        let cache = uia.CreateCacheRequest()?;
        for id in [
            UIA_ProcessIdPropertyId,
            UIA_ControlTypePropertyId,
            UIA_NamePropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_IsOffscreenPropertyId,
        ] {
            cache.AddProperty(id)?;
        }
        cache.SetTreeScope(TreeScope_Element)?;
        let walker = uia.RawViewWalker()?;
        let mut node = uia.ElementFromPointBuildCache(point, &cache)?;
        for _ in 0..8 {
            if Instant::now() >= deadline || node.CachedProcessId()? as u32 != pid {
                break;
            }
            let kind = node.CachedControlType()?;
            if kind == UIA_ListItemControlTypeId || kind == UIA_DataItemControlTypeId {
                let snapshot = Snapshot {
                    kind,
                    name: node.CachedName()?,
                    bounds: node.CachedBoundingRectangle()?,
                };
                if snapshot.valid(point) && node.CachedIsEnabled()?.as_bool() && !node.CachedIsOffscreen()?.as_bool() {
                    return Ok(Some((node, snapshot)));
                }
                break;
            }
            if kind == UIA_ListControlTypeId || kind == UIA_WindowControlTypeId {
                break;
            }
            node = walker.GetParentElementBuildCache(&node, &cache)?;
        }
    }
    Ok(None)
}

impl Source {
    pub(super) fn prepare(source: &Hit, destination: &Hit, point: POINT) -> Result<Option<Self>, String> {
        if !file_view(source, destination)? {
            return Ok(None);
        }
        super::probe::check_input_access(source.process.pid)?;
        // SAFETY: created, queried and dropped on the session MTA.
        let uia: IUIAutomation2 = unsafe {
            let uia: IUIAutomation2 =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).map_err(|_| UNAVAILABLE)?;
            uia.SetConnectionTimeout(75).map_err(|_| UNAVAILABLE)?;
            uia.SetTransactionTimeout(75).map_err(|_| UNAVAILABLE)?;
            uia
        };
        let (element, snapshot) = item(&uia, source.process.pid, point)
            .map_err(|_| UNAVAILABLE)?
            .ok_or(UNAVAILABLE)?;
        Ok(Some(Self { uia, element, snapshot }))
    }

    pub(super) fn verify(&self, pid: u32, point: POINT) -> Result<(), String> {
        let (current, snapshot) = item(&self.uia, pid, point)
            .map_err(|_| UNAVAILABLE)?
            .ok_or(UNAVAILABLE)?;
        // SAFETY: both elements belong to the same local UIA client.
        if snapshot != self.snapshot
            || !unsafe { self.uia.CompareElements(&self.element, &current) }.is_ok_and(|v| v.as_bool())
        {
            return Err("off_target_window: Explorer item changed".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reused_row_cannot_silently_change_names_or_bounds() {
        let row = |name: &str, top| Snapshot {
            name: BSTR::from(name),
            kind: UIA_ListItemControlTypeId,
            bounds: RECT {
                left: 0,
                top,
                right: 100,
                bottom: top + 30,
            },
        };
        assert!(row("a", 0) == row("a", 0));
        assert!(row("a", 0) != row("b", 0));
        assert!(row("a", 0) != row("a", 1));
    }

    #[test]
    fn shell_scope() {
        assert!(shell_root("CabinetWClass"));
        assert!(shell_root("WorkerW"));
        assert!(!shell_root("Shell_TrayWnd"));
        assert!(!shell_root("Chrome_WidgetWin_1"));
    }

    #[test]
    fn item_must_be_named_and_cover_the_physical_point() {
        let mut row = Snapshot {
            name: BSTR::from("a"),
            bounds: RECT {
                left: -20,
                top: 10,
                right: 0,
                bottom: 30,
            },
            kind: UIA_ListItemControlTypeId,
        };
        let point = POINT { x: -20, y: 10 };
        assert!(row.valid(point));
        assert!(!row.valid(POINT { x: 0, y: 10 }));
        assert!(!row.valid(POINT { x: -1, y: 30 }));
        row.kind = UIA_TextControlTypeId;
        assert!(!row.valid(point));
        row.kind = UIA_DataItemControlTypeId;
        row.name = BSTR::new();
        assert!(!row.valid(point));
    }
}
