//! Independent, local geometry pass. Never request ValuePattern or send this
//! data over the session. Unknown owners/secure state also mask their bounds.

use super::board::{Scan, padded};
use crate::uia;
use crate::win::probe;
use powerdive_client_core::privacy::TargetBinding;
use powerdive_client_core::protocol::AxElement;
use powerdive_client_core::safety::StopToken;
use std::time::{Duration, Instant};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation2, IUIAutomationCacheRequest, TreeScope_Element, UIA_PROPERTY_ID,
};

pub(super) struct Guard {
    uia: IUIAutomation2,
    cache: IUIAutomationCacheRequest,
}

impl Guard {
    pub fn new() -> windows::core::Result<Self> {
        // SAFETY: the overlay worker owns this MTA and all the interfaces.
        unsafe {
            let uia: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            uia.SetConnectionTimeout(75)?;
            uia.SetTransactionTimeout(75)?;
            let cache = uia.CreateCacheRequest()?;
            for id in uia::property::CACHED {
                cache.AddProperty(UIA_PROPERTY_ID(id))?;
            }
            cache.SetTreeScope(TreeScope_Element)?;

            Ok(Self { uia, cache })
        }
    }

    pub fn scan(&self, id: isize, target: TargetBinding, stop: &StopToken, exit: &StopToken) -> Result<Scan, String> {
        const ERROR: &str = "draw_secure_field: cannot verify the selected window";
        stop.check()?;
        exit.check()?;
        let began = Instant::now();
        let deadline = began + Duration::from_millis(380);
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
            let window = self
                .uia
                .ElementFromHandleBuildCache(hwnd, &self.cache)
                .map_err(|_| ERROR)?;
            let walker = self.uia.RawViewWalker().map_err(|_| ERROR)?;
            let mut webview = probe::memo_webview(target);
            let mut budget = 12000;
            let mut children = std::collections::HashSet::new();
            let complete = crate::win::ax::walk(
                window.clone(),
                &mut budget,
                began + Duration::from_millis(230),
                || {
                    stop.check()?;
                    exit.check()
                },
                crate::win::ax::navigate(&walker, &self.cache),
                |item, _| {
                    let pid = item.CachedProcessId().ok().map(|p| p as u32);
                    let secure = item.CachedIsPassword().ok().map(|b| b.as_bool());
                    let readable = uia::readable_with_webview(target, pid, secure, &mut webview);
                    if readable
                        && let Some(id) = pid
                        && id != target.pid
                    {
                        children.insert(id);
                    }
                    let Ok(r) = item.CachedBoundingRectangle() else {
                        if !readable {
                            return Err(ERROR.into());
                        }
                        return Ok(readable);
                    };
                    let rect = [
                        f64::from(r.left),
                        f64::from(r.top),
                        f64::from(r.right) - f64::from(r.left),
                        f64::from(r.bottom) - f64::from(r.top),
                    ];
                    if rect[2] <= 0. || rect[3] <= 0. {
                        return Ok(readable);
                    }
                    if !readable {
                        scan.protected.push(padded(rect, 2.));
                        return Ok(readable);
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
                    Ok(true)
                },
            )?;
            // A busy provider may exhaust the geometry budget. Finish only
            // the security pass via a filtered walker, preserving the labels
            // already gathered instead of hiding every large document.
            if !complete
                && !self.protected_only(
                    &window,
                    target,
                    &children,
                    deadline,
                    || {
                        stop.check()?;
                        exit.check()
                    },
                    &mut scan,
                )?
            {
                // Unvisited branches may contain passwords. Mask the unverified
                // window for this refresh without aborting other overlays.
                let mut rect = windows::Win32::Foundation::RECT::default();
                windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut rect).map_err(|_| ERROR)?;
                scan.protected.push([
                    rect.left.into(),
                    rect.top.into(),
                    (rect.right - rect.left).into(),
                    (rect.bottom - rect.top).into(),
                ]);
            }
        }
        stop.check()?;
        exit.check()?;
        if root()? != hwnd {
            return Err(ERROR.into());
        }
        Ok(scan)
    }

    fn protected_only(
        &self,
        root: &windows::Win32::UI::Accessibility::IUIAutomationElement,
        target: TargetBinding,
        children: &std::collections::HashSet<u32>,
        deadline: Instant,
        check: impl FnMut() -> Result<(), String>,
        scan: &mut Scan,
    ) -> Result<bool, String> {
        use windows::Win32::UI::Accessibility::{UIA_IsPasswordPropertyId, UIA_ProcessIdPropertyId};
        const ERROR: &str = "draw_secure_field: cannot verify protected controls";
        // SAFETY: this worker owns all interfaces. Match everything except
        // explicitly non-password controls of verified processes.
        unsafe {
            let owner = |pid: u32| {
                self.uia
                    .CreatePropertyCondition(UIA_ProcessIdPropertyId, &(pid as i32).into())
            };
            let mut allowed = owner(target.pid).map_err(|_| ERROR)?;
            for &pid in children {
                if !probe::webview(target, pid) {
                    return Ok(false);
                }
                allowed = self
                    .uia
                    .CreateOrCondition(&allowed, &owner(pid).map_err(|_| ERROR)?)
                    .map_err(|_| ERROR)?;
            }
            let plain = self
                .uia
                .CreatePropertyCondition(UIA_IsPasswordPropertyId, &false.into())
                .map_err(|_| ERROR)?;
            let safe = self.uia.CreateAndCondition(&allowed, &plain).map_err(|_| ERROR)?;
            let condition = self.uia.CreateNotCondition(&safe).map_err(|_| ERROR)?;
            let walker = self.uia.CreateTreeWalker(&condition).map_err(|_| ERROR)?;
            crate::win::ax::walk(
                root.clone(),
                &mut 12000,
                deadline,
                check,
                crate::win::ax::navigate(&walker, &self.cache),
                |item, depth| {
                    if depth == 0 {
                        return Ok(true);
                    }
                    let r = item.CachedBoundingRectangle().map_err(|_| ERROR)?;
                    if r.right > r.left && r.bottom > r.top {
                        scan.protected.push(padded(
                            [
                                r.left.into(),
                                r.top.into(),
                                f64::from(r.right) - f64::from(r.left),
                                f64::from(r.bottom) - f64::from(r.top),
                            ],
                            2.,
                        ));
                    }
                    Ok(true)
                },
            )
        }
    }
}
