//! Independent, local geometry pass. Never request ValuePattern or send this
//! data over the session. Unknown owners/secure state also mask their bounds.

use super::board::{Scan, padded};
use crate::uia;
use crate::win::probe;
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::AxElement;
use freefall_client_core::safety::StopToken;
use std::time::{Duration, Instant};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation2, IUIAutomationCacheRequest, IUIAutomationCondition, TreeScope_Element,
    TreeScope_Subtree, UIA_PROPERTY_ID,
};

pub(super) struct Guard {
    uia: IUIAutomation2,
    cache: IUIAutomationCacheRequest,
    all: IUIAutomationCondition,
}

impl Guard {
    pub fn new() -> windows::core::Result<Self> {
        // SAFETY: the overlay worker owns this MTA and all the interfaces.
        unsafe {
            let uia: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            uia.SetConnectionTimeout(300)?;
            uia.SetTransactionTimeout(300)?;
            let cache = uia.CreateCacheRequest()?;
            for id in uia::property::CACHED {
                cache.AddProperty(UIA_PROPERTY_ID(id))?;
            }
            cache.SetTreeScope(TreeScope_Element)?;
            let all = uia.CreateTrueCondition()?;
            Ok(Self { uia, cache, all })
        }
    }

    pub fn scan(&self, id: isize, target: TargetBinding, stop: &StopToken, exit: &StopToken) -> Result<Scan, String> {
        const ERROR: &str = "draw_secure_field: cannot verify the selected window";
        stop.check()?;
        exit.check()?;
        let deadline = Instant::now() + Duration::from_millis(800);
        let root = || {
            let (pid, raw) = probe::owner_of(probe::hwnd(id));
            (pid == target.pid
                && probe::pid_of(probe::hwnd(raw)) == pid
                && probe::start_time(pid) == Some(target.start_time))
            .then_some(probe::hwnd(raw))
            .ok_or(ERROR)
        };
        let hwnd = root()?;
        let mut scan = Scan::default();
        // SAFETY: a fresh, bounded UIA read starting at the verified target only.
        unsafe {
            let window = self.uia.ElementFromHandle(hwnd).map_err(|_| ERROR)?;
            let nodes = window
                .FindAllBuildCache(TreeScope_Subtree, &self.all, &self.cache)
                .map_err(|_| ERROR)?;
            let count = nodes.Length().map_err(|_| ERROR)?;
            if !(1..=3000).contains(&count) {
                return Err(ERROR.into());
            }
            for i in 0..count {
                if Instant::now() >= deadline {
                    return Err(ERROR.into());
                }
                stop.check()?;
                exit.check()?;
                let item = nodes.GetElement(i).map_err(|_| ERROR)?;
                let pid = item.CachedProcessId().ok().map(|p| p as u32);
                let secure = item.CachedIsPassword().ok().map(|b| b.as_bool());
                let readable = uia::readable(target, pid, secure);
                let Ok(r) = item.CachedBoundingRectangle() else {
                    if !readable {
                        return Err(ERROR.into());
                    }
                    continue;
                };
                let rect = [
                    f64::from(r.left),
                    f64::from(r.top),
                    f64::from(r.right) - f64::from(r.left),
                    f64::from(r.bottom) - f64::from(r.top),
                ];
                if rect[2] <= 0. || rect[3] <= 0. {
                    continue;
                }
                if !readable {
                    scan.protected.push(padded(rect, 2.));
                    continue;
                }
                let nonempty = |s: windows::core::Result<windows::core::BSTR>| {
                    s.ok().map(|s| s.to_string()).filter(|s| !s.trim().is_empty())
                };
                let role = uia::role(item.CachedControlType().map(|v| v.0).unwrap_or_default());
                if role != "group" {
                    scan.elements.push((
                        AxElement {
                            role: role.into(),
                            title: nonempty(item.CachedName()),
                            id: nonempty(item.CachedAutomationId()),
                            label: nonempty(item.CachedHelpText()),
                            ..Default::default()
                        },
                        rect,
                    ));
                }
            }
        }
        if root()? != hwnd || Instant::now() >= deadline {
            return Err(ERROR.into());
        }
        Ok(scan)
    }
}
