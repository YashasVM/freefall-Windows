//! UI Automation on the bound target only: ElementFromHandleBuildCache on each
//! of the target's top-level windows with one cache request (control view,
//! subtree), then `uia::to_ax`. Field values are read afterwards for plain
//! text fields only; a password field, and anything under one, is never read.
//!
//! A Store app is read from its CoreWindow (winlist::owner), never from the
//! frame host that draws every Store app.
//!
//! Acting never touches the pointer: InvokePattern, TogglePattern,
//! SelectionItemPattern, ExpandCollapsePattern, ValuePattern.SetValue and
//! SetFocus on the element the session picked from the table, and as the last
//! press choice LegacyIAccessible DoDefaultAction (classic Win32 controls with
//! none of those patterns). One action is chosen in `uia::plan_act`; never a
//! password field.

use std::time::{Duration, Instant};

use freefall_client_core::backend::{Accessibility, AxAction};
use freefall_client_core::privacy::{AxNode, TargetBinding};
use freefall_client_core::protocol::AxElement;
use freefall_client_core::safety::StopToken;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation2, IUIAutomationCacheRequest, IUIAutomationElement,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationValuePattern, TreeScope_Subtree,
    UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId,
    UIA_ExpandCollapsePatternId, UIA_HelpTextPropertyId, UIA_InvokePatternId, UIA_IsEnabledPropertyId,
    UIA_IsPasswordPropertyId, UIA_LegacyIAccessiblePatternId, UIA_NamePropertyId, UIA_PROPERTY_ID,
    UIA_ProcessIdPropertyId, UIA_SelectionItemPatternId, UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::core::BSTR;

use super::probe;
use crate::uia::{self, Patterns, UiaAct, UiaElement, property};
use crate::winlist;

// The pure module's ids are the SDK's: checked when this compiles for Windows.
const _: () = {
    assert!(UIA_BoundingRectanglePropertyId.0 == property::BOUNDING_RECTANGLE);
    assert!(UIA_ProcessIdPropertyId.0 == property::PROCESS_ID);
    assert!(UIA_ControlTypePropertyId.0 == property::CONTROL_TYPE);
    assert!(UIA_NamePropertyId.0 == property::NAME);
    assert!(UIA_IsEnabledPropertyId.0 == property::IS_ENABLED);
    assert!(UIA_AutomationIdPropertyId.0 == property::AUTOMATION_ID);
    assert!(UIA_HelpTextPropertyId.0 == property::HELP_TEXT);
    assert!(UIA_IsPasswordPropertyId.0 == property::IS_PASSWORD);
};

/// Bounds of one read, so a huge app cannot stall the session.
const MAX_NODES: usize = 3000;
const MAX_DEPTH: usize = 40;

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("uia: {what}: {e}")
}

pub struct WinAx {
    uia: IUIAutomation2,
    foreground: bool,
    stop: StopToken,
    cache: IUIAutomationCacheRequest,
    /// Live elements of the last read, indexed by `UiaElement::handle`.
    store: Vec<(IUIAutomationElement, Option<usize>)>,
    deadline: Instant,
    last: Vec<UiaElement>,
}

impl WinAx {
    pub fn new() -> Result<WinAx, String> {
        // SAFETY: COM is initialized (MTA) by win::init.
        unsafe {
            let uia: IUIAutomation2 =
                CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).map_err(err("CUIAutomation8"))?;
            uia.SetConnectionTimeout(500).map_err(err("connection timeout"))?;
            uia.SetTransactionTimeout(500).map_err(err("transaction timeout"))?;
            let cache = uia.CreateCacheRequest().map_err(err("cache request"))?;
            for id in property::CACHED {
                cache.AddProperty(UIA_PROPERTY_ID(id)).map_err(err("cache property"))?;
            }
            cache.SetTreeScope(TreeScope_Subtree).map_err(err("tree scope"))?;
            cache
                .SetTreeFilter(&uia.ControlViewCondition().map_err(err("control view"))?)
                .map_err(err("tree filter"))?;
            Ok(WinAx {
                uia,
                foreground: false,
                stop: StopToken::default(),
                cache,
                store: Vec::new(),
                deadline: Instant::now(),
                last: Vec::new(),
            })
        }
    }

    pub fn with_stop(mut self, stop: StopToken) -> Self {
        self.stop = stop;
        self
    }

    pub(super) fn require_foreground(mut self, required: bool) -> Self {
        self.foreground = required;
        self
    }

    fn check(&self) -> Result<(), String> {
        self.stop.check()?;
        if Instant::now() >= self.deadline {
            return Err("uia: operation timed out".into());
        }
        Ok(())
    }

    // A cached child can belong to another process or become protected between
    // cache creation and dispatch. Recheck its entire cached ancestry, ending
    // at the actual field immediately before touching the value or acting.
    fn verify(&self, handle: usize, target: TargetBinding) -> Result<(), String> {
        self.check()?;
        let (e, parent) = self.store.get(handle).ok_or("stale_target")?;
        if let Some(parent) = parent {
            self.verify(*parent, target)?;
        }
        // SAFETY: live elements from this apartment. Failed queries deny access.
        let (pid, password) = unsafe {
            (
                e.CurrentProcessId().ok().map(|v| v as u32),
                e.CurrentIsPassword().ok().map(|v| v.as_bool()),
            )
        };
        if !uia::readable(target, pid, password) || probe::start_time(target.pid) != Some(target.start_time) {
            return Err("stale_target".into());
        }
        self.check()
    }

    fn read(
        &mut self,
        e: &IUIAutomationElement,
        target: TargetBinding,
        parent: Option<usize>,
        depth: usize,
    ) -> Result<Option<UiaElement>, String> {
        self.check()?;
        // SAFETY: cached reads on an element from this thread's UIA client.
        unsafe {
            let pid = e.CachedProcessId().ok().map(|p| p as u32);
            let password = e.CachedIsPassword().ok().map(|b| b.as_bool());
            if !uia::readable(target, pid, password) {
                return Ok(None);
            }
            let control_type = e.CachedControlType().map(|c| c.0).unwrap_or(0);
            let r = e.CachedBoundingRectangle().unwrap_or_default();
            let mut out = UiaElement {
                handle: self.store.len(),
                control_type,
                name: e.CachedName().map(|s| s.to_string()).unwrap_or_default(),
                automation_id: e.CachedAutomationId().map(|s| s.to_string()).unwrap_or_default(),
                help_text: e.CachedHelpText().map(|s| s.to_string()).unwrap_or_default(),
                is_enabled: e.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(false),
                is_password: false,
                process_id: target.pid,
                // Screen rect for now; mapped to frame pixels by `tree`.
                rect: [
                    r.left as i64,
                    r.top as i64,
                    r.right as i64 - r.left as i64,
                    r.bottom as i64 - r.top as i64,
                ],
                ..Default::default()
            };
            self.store.push((e.clone(), parent));
            if uia::reads_value(control_type, false, false)
                && let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            {
                self.verify(out.handle, target)?;
                if let Ok(v) = p.CurrentValue() {
                    self.verify(out.handle, target)?;
                    out.value = Some(uia::clip_value(&v.to_string()));
                }
            }
            if depth < MAX_DEPTH
                && self.store.len() < MAX_NODES
                && let Ok(children) = e.GetCachedChildren()
            {
                let n = children.Length().unwrap_or(0);
                for i in 0..n.min(MAX_NODES as i32) {
                    if self.store.len() >= MAX_NODES {
                        break;
                    }
                    if let Ok(c) = children.GetElement(i)
                        && let Some(child) = self.read(&c, target, Some(out.handle), depth + 1)?
                    {
                        out.children.push(child);
                    }
                }
            }
            Ok(Some(out))
        }
    }

    fn patterns(e: &IUIAutomationElement) -> Patterns {
        // SAFETY: pattern queries on a live element; failures mean "not supported".
        unsafe {
            Patterns {
                invoke: e
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .is_ok(),
                toggle: e
                    .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                    .is_ok(),
                selection_item: e
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                    .is_ok(),
                expand_collapse: e
                    .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                    .is_ok(),
                value: e
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .is_ok(),
                default_action: e
                    .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
                    .and_then(|p| p.CurrentDefaultAction())
                    .is_ok_and(|a| !a.is_empty()),
            }
        }
    }
}

fn map_rects(e: &mut UiaElement, region: [f64; 4], frame: [u32; 2]) {
    let r = e.rect;
    e.rect = uia::frame_rect([r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64], region, frame);
    for c in &mut e.children {
        map_rects(c, region, frame);
    }
}

impl Accessibility for WinAx {
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.deadline = Instant::now() + Duration::from_secs(3);
        self.check()?;
        self.store.clear();
        self.last.clear();
        if probe::start_time(target.pid) != Some(target.start_time) {
            return Err("uia: the target app exited".into());
        }
        // Only the target's own top-level windows: no other process is read.
        let windows = probe::windows();
        for (hwnd, _) in winlist::paint_order(&windows, target).into_iter().rev() {
            self.check()?;
            if self.store.len() >= MAX_NODES {
                break;
            }
            // A Store app is read from its CoreWindow: the frame around it
            // belongs to the frame host, and to_ax drops other processes' nodes.
            let (pid, root) = probe::owner_of(probe::hwnd(hwnd));
            if pid != target.pid
                || probe::pid_of(probe::hwnd(root)) != target.pid
                || probe::start_time(pid) != Some(target.start_time)
            {
                continue; // changed owner between the list and the read
            }
            // SAFETY: a window of the target, checked just above.
            let root = match unsafe { self.uia.ElementFromHandleBuildCache(probe::hwnd(root), &self.cache) } {
                Ok(r) => r,
                Err(_) => continue, // closed between the list and the read
            };
            if let Some(mut e) = self.read(&root, target, None, 0)? {
                map_rects(&mut e, region, frame);
                self.last.push(e);
            }
        }
        self.check()?;
        if probe::start_time(target.pid) != Some(target.start_time) {
            return Err("stale_target".into());
        }
        let start = probe::memo_start_time();
        Ok(self.last.iter().map(|e| uia::to_ax(e, &start)).collect())
    }

    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        self.deadline = Instant::now() + Duration::from_secs(3);
        self.check()?;
        let start = probe::memo_start_time();
        let found = uia::locate(&self.last, element, &start, target)
            .ok_or("stale_target")?
            .clone();
        let live = &self.store.get(found.handle).ok_or("stale_target")?.0;
        let verify = || -> Result<(), String> {
            self.verify(found.handle, target)?;
            // SAFETY: compare live identity and geometry with the just-read snapshot.
            unsafe {
                if live.CurrentControlType().map_err(err("type"))?
                    != live.CachedControlType().map_err(err("cached type"))?
                    || live.CurrentName().map_err(err("name"))? != live.CachedName().map_err(err("cached name"))?
                    || live.CurrentAutomationId().map_err(err("id"))?
                        != live.CachedAutomationId().map_err(err("cached id"))?
                    || live.CurrentBoundingRectangle().map_err(err("bounds"))?
                        != live.CachedBoundingRectangle().map_err(err("cached bounds"))?
                    || !live.CurrentIsEnabled().is_ok_and(|b| b.as_bool())
                {
                    return Err("stale_target".into());
                }
            }
            self.verify(found.handle, target)?;
            if self.foreground && !super::input::in_front(target) {
                return Err("off_target_window: drive target lost focus".into());
            }
            self.stop.check()
        };
        verify()?;
        let mut e = found.clone();
        e.patterns = Self::patterns(live);
        // The current text, to append to (never read for a password field:
        // plan_act refuses those before anything is read or written).
        let current = if matches!(action, AxAction::Insert(_)) && uia::reads_value(e.control_type, e.is_password, false)
        {
            // SAFETY: ValuePattern on a live, non-password element of the target.
            unsafe {
                let p = live
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .ok();
                if let Some(p) = &p
                    && p.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(true)
                {
                    return Err("bad_command: the field is read-only".into());
                }
                verify()?;
                let value = p.and_then(|p| p.CurrentValue().ok());
                verify()?;
                value.map(|v| v.to_string())
            }
        } else {
            None
        };
        let act = uia::plan_act(&e, action, current.as_deref())?;
        // Fetch the pattern first. A slow provider cannot leave an unchecked
        // gap between the final ownership/password check and the action.
        macro_rules! apply {
            ($pattern:ty, $id:expr, $method:ident $(, $arg:expr)?) => {{
                let p = live.GetCurrentPatternAs::<$pattern>($id).map_err(err("pattern"))?;
                verify()?;
                p.$method($($arg)?)
            }};
        }
        // SAFETY: pattern calls on a verified element of the bound target.
        unsafe {
            match &act {
                UiaAct::Invoke => apply!(IUIAutomationInvokePattern, UIA_InvokePatternId, Invoke),
                UiaAct::Toggle => apply!(IUIAutomationTogglePattern, UIA_TogglePatternId, Toggle),
                UiaAct::Select => apply!(IUIAutomationSelectionItemPattern, UIA_SelectionItemPatternId, Select),
                UiaAct::Expand => apply!(IUIAutomationExpandCollapsePattern, UIA_ExpandCollapsePatternId, Expand),
                UiaAct::DefaultAction => apply!(
                    IUIAutomationLegacyIAccessiblePattern,
                    UIA_LegacyIAccessiblePatternId,
                    DoDefaultAction
                ),
                UiaAct::Focus => {
                    verify()?;
                    live.SetFocus()
                }
                UiaAct::SetValue(v) => apply!(
                    IUIAutomationValuePattern,
                    UIA_ValuePatternId,
                    SetValue,
                    &BSTR::from(v.as_str())
                ),
            }
        }
        .map_err(err("act"))?;
        Ok(act.via())
    }
}
