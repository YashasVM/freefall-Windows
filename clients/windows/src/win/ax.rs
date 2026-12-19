//! UI Automation on the bound target only: ElementFromHandleBuildCache on each
//! of the target's top-level windows with one cache request (control view,
//! one element per step), then `uia::to_ax`. Field values are read afterwards for plain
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

use powerdive_client_core::backend::{Accessibility, AxAction, Foreground};
use powerdive_client_core::privacy::{AxNode, TargetBinding};
use powerdive_client_core::protocol::AxElement;
use powerdive_client_core::safety::StopToken;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    CUIAutomation8, IUIAutomation2, IUIAutomationCacheRequest, IUIAutomationElement,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationValuePattern, TreeScope_Element,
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

/// A DFS holds only the path. Never ask for the root's next sibling.
pub(super) fn walk<T>(
    root: T,
    remaining: &mut usize,
    deadline: Instant,
    mut check: impl FnMut() -> Result<(), String>,
    mut next: impl FnMut(&T, bool) -> Result<Option<T>, String>,
    mut visit: impl FnMut(&T, usize) -> Result<bool, String>,
) -> Result<bool, String> {
    let mut path = vec![root];
    let mut entering = true;
    while !path.is_empty() {
        check()?;
        if *remaining == 0 || Instant::now() >= deadline {
            return Ok(false);
        }
        let depth = path.len() - 1;
        let node = &path[depth];
        if entering {
            *remaining -= 1;
            let descend = visit(node, depth)?;
            if descend && depth == MAX_DEPTH {
                return Ok(false);
            }
            check()?;
            if *remaining == 0 || Instant::now() >= deadline {
                return Ok(false);
            }
            if descend && let Some(child) = next(node, true)? {
                path.push(child);
                continue;
            }
            entering = false;
            continue;
        }
        if depth > 0
            && let Some(sibling) = next(node, false)?
        {
            path[depth] = sibling;
            entering = true;
        } else {
            path.pop();
        }
    }
    Ok(true)
}

pub(super) fn navigate<'a>(
    walker: &'a windows::Win32::UI::Accessibility::IUIAutomationTreeWalker,
    cache: &'a IUIAutomationCacheRequest,
) -> impl FnMut(&IUIAutomationElement, bool) -> Result<Option<IUIAutomationElement>, String> + 'a {
    move |node, child| {
        // SAFETY: the walker and element belong to the calling apartment.
        let result = unsafe {
            if child {
                walker.GetFirstChildElementBuildCache(node, cache)
            } else {
                walker.GetNextSiblingElementBuildCache(node, cache)
            }
        };
        match result {
            Ok(e) => Ok(Some(e)),
            // windows-rs projects a successful null COM interface as Error::empty().
            Err(e) if e.code() == windows::core::Error::empty().code() => Ok(None),
            Err(e) => Err(err("navigate")(e)),
        }
    }
}

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("uia: {what}: {e}")
}

pub struct WinAx {
    uia: IUIAutomation2,
    foreground: bool,
    allowed: Vec<TargetBinding>,
    desktop: Option<(Foreground, [f64; 4])>,
    desktop_frame: [u32; 2],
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
            uia.SetConnectionTimeout(75).map_err(err("connection timeout"))?;
            uia.SetTransactionTimeout(75).map_err(err("transaction timeout"))?;
            let cache = uia.CreateCacheRequest().map_err(err("cache request"))?;
            for id in property::CACHED {
                cache.AddProperty(UIA_PROPERTY_ID(id)).map_err(err("cache property"))?;
            }
            cache
                .AddProperty(windows::Win32::UI::Accessibility::UIA_IsOffscreenPropertyId)
                .map_err(err("offscreen"))?;
            cache.SetTreeScope(TreeScope_Element).map_err(err("tree scope"))?;
            cache
                .SetTreeFilter(&uia.ControlViewCondition().map_err(err("control view"))?)
                .map_err(err("tree filter"))?;
            Ok(WinAx {
                uia,
                foreground: false,
                allowed: Vec::new(),
                desktop: None,
                desktop_frame: [0; 2],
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

    pub(super) fn allow_apps(mut self, apps: Vec<TargetBinding>) -> Self {
        self.allowed = apps;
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
        self.verify_path(handle, target, &mut Default::default())
    }
    fn verify_path(
        &self,
        handle: usize,
        target: TargetBinding,
        verified: &mut std::collections::HashSet<usize>,
    ) -> Result<(), String> {
        self.check()?;
        let (e, parent) = self.store.get(handle).ok_or("stale_target")?;
        if let Some(parent) = parent
            && !verified.contains(parent)
        {
            self.verify_path(*parent, target, verified)?;
            verified.insert(*parent);
        }
        // SAFETY: live elements from this apartment. Failed queries deny access.
        let (pid, password) = unsafe {
            (
                e.CurrentProcessId().ok().map(|v| v as u32),
                e.CurrentIsPassword().ok().map(|v| v.as_bool()),
            )
        };
        if !uia::readable_with_webview(target, pid, password, |id| probe::webview(target, id))
            || probe::start_time(target.pid) != Some(target.start_time)
        {
            return Err("stale_target".into());
        }
        self.check()
    }

    /// A live COM reference can survive reparenting into a sibling window.
    /// Check the control-view path back to the exact foreground root.
    fn verify_ancestry(&self, mut handle: usize, scope: Foreground) -> Result<(), String> {
        // SAFETY: UIA objects and walker belong to this apartment.
        unsafe {
            let walker = self.uia.ControlViewWalker().map_err(err("control walker"))?;
            loop {
                self.check()?;
                let (node, parent) = self.store.get(handle).ok_or("stale_target")?;
                let Some(parent) = parent else {
                    let root = self
                        .uia
                        .ElementFromHandle(probe::hwnd(scope.root))
                        .map_err(|_| "stale_target")?;
                    return self
                        .uia
                        .CompareElements(node, &root)
                        .is_ok_and(|v| v.as_bool())
                        .then_some(())
                        .ok_or_else(|| "stale_target".into());
                };
                let actual = walker.GetParentElement(node).map_err(|_| "stale_target")?;
                let expected = &self.store.get(*parent).ok_or("stale_target")?.0;
                if !self.uia.CompareElements(&actual, expected).is_ok_and(|v| v.as_bool()) {
                    return Err("stale_target".into());
                }
                handle = *parent;
            }
        }
    }

    fn read(
        &mut self,
        e: &IUIAutomationElement,
        target: TargetBinding,
        parent: Option<usize>,
        verified: &mut std::collections::HashSet<usize>,
        webview: &mut impl FnMut(u32) -> bool,
    ) -> Result<Option<UiaElement>, String> {
        self.check()?;
        // SAFETY: cached reads on an element from this thread's UIA client.
        unsafe {
            let pid = e.CachedProcessId().ok().map(|p| p as u32);
            let password = e.CachedIsPassword().ok().map(|b| b.as_bool());
            if !uia::readable_with_webview(target, pid, password, webview) {
                return Ok(None);
            }
            let control_type = e.CachedControlType().map(|c| c.0).unwrap_or(0);
            let r = e.CachedBoundingRectangle().unwrap_or_default();
            if self.desktop.is_some() && !e.CachedIsOffscreen().is_ok_and(|v| !v.as_bool()) {
                return Ok(None);
            }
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
            if let Some((scope, region)) = self.desktop
                && !visible_center(scope, region, out.rect)
            {
                out.rect = [0; 4];
            }
            self.store.push((e.clone(), parent));
            if self.desktop.is_none()
                && uia::reads_value(control_type, false, false)
                && let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            {
                self.verify_path(out.handle, target, verified)?;
                if let Ok(v) = p.CurrentValue() {
                    self.verify_path(out.handle, target, verified)?;
                    out.value = Some(uia::clip_value(&v.to_string()));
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

fn attach_child(path: &mut Vec<UiaElement>) {
    let child = path.pop().unwrap();
    path.last_mut().unwrap().children.push(child);
}

fn map_rects(e: &mut UiaElement, region: [f64; 4], frame: [u32; 2]) {
    let r = e.rect;
    e.rect = uia::frame_rect([r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64], region, frame);
    for c in &mut e.children {
        map_rects(c, region, frame);
    }
}

fn visible_center(scope: Foreground, region: [f64; 4], rect: [i64; 4]) -> bool {
    let [x, y, w, h] = region;
    let [l, t, r, b] = scope.bounds.map(f64::from);
    let [left, top, width, height] = rect.map(|v| v as f64);
    let (cx, cy) = (left + width / 2., top + height / 2.);
    width > 0. && height > 0. && cx >= x.max(l) && cy >= y.max(t) && cx < (x + w).min(r) && cy < (y + h).min(b)
}

impl WinAx {
    fn scan(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.deadline = Instant::now() + Duration::from_millis(380);
        self.check()?;
        self.store.clear();
        self.last.clear();
        if probe::start_time(target.pid) != Some(target.start_time) {
            return Err("uia: the target app exited".into());
        }
        // Only the target's own top-level windows: no other process is read.
        let windows = match self.desktop {
            Some((f, _)) => vec![(
                f.window,
                powerdive_client_core::privacy::WindowInfo {
                    owner: f.owner,
                    on_screen: true,
                    rect: region,
                },
            )],
            None => probe::windows(),
        };
        let mut remaining = MAX_NODES;
        let mut verified = std::collections::HashSet::new();
        let mut webview = probe::memo_webview(target);
        let stop = self.stop.clone();
        // SAFETY: this apartment owns the client and walker.
        let walker = unsafe { self.uia.ControlViewWalker() }.map_err(err("control walker"))?;
        let cache = self.cache.clone();
        for (hwnd, _) in winlist::paint_order(&windows, target).into_iter().rev() {
            self.stop.check()?;
            if Instant::now() >= self.deadline || remaining == 0 {
                break;
            }
            // A Store app is read from its CoreWindow: the frame around it
            // belongs to the frame host, and to_ax drops other processes' nodes.
            let (pid, root) = probe::owner_of(probe::hwnd(hwnd));
            if self
                .desktop
                .is_some_and(|(f, _)| root != f.root || probe::foreground(region) != Some(f))
                || pid != target.pid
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
            let mut path: Vec<UiaElement> = Vec::new();
            let read = walk(
                root,
                &mut remaining,
                self.deadline,
                || stop.check(),
                navigate(&walker, &cache),
                |node, depth| {
                    while path.len() > depth {
                        attach_child(&mut path);
                    }
                    let parent = path.last().map(|e| e.handle);
                    if let Some(out) = self.read(node, target, parent, &mut verified, &mut webview)? {
                        path.push(out);
                        Ok(true)
                    } else {
                        Ok(false)
                    }
                },
            );
            self.stop.check()?;
            if let Err(e) = read
                && Instant::now() < self.deadline
            {
                return Err(e);
            }
            while path.len() > 1 {
                attach_child(&mut path);
            }
            if let Some(mut e) = path.pop() {
                map_rects(&mut e, region, frame);
                self.last.push(e);
            }
        }
        self.stop.check()?;
        if probe::start_time(target.pid) != Some(target.start_time) {
            return Err("stale_target".into());
        }
        let start = probe::memo_start_time();
        Ok(self.last.iter().map(|e| uia::to_ax(e, &start)).collect())
    }
}

impl Accessibility for WinAx {
    fn supports_foreground(&self) -> bool {
        self.foreground
    }
    fn foreground(&self, region: [f64; 4]) -> Option<Foreground> {
        probe::foreground(region).filter(|f| self.allowed.is_empty() || self.allowed.contains(&f.owner))
    }
    fn foreground_tree(&mut self, scope: Foreground, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.desktop = Some((scope, region));
        self.desktop_frame = frame;
        self.scan(scope.owner, region, frame)
    }
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.desktop = None;
        self.scan(target, region, frame)
    }

    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        self.deadline = Instant::now() + Duration::from_secs(3);
        self.check()?;
        let start = probe::memo_start_time();
        // An ambiguous cache hit gets one bounded rescan of this window.
        // Never retry a failed live check or an attempted action.
        let found = match uia::locate(&self.last, element, &start, target) {
            Some(found) => found,
            None => {
                let (scope, region) = self.desktop.ok_or("stale_target")?;
                if scope.owner != target || probe::foreground(region) != Some(scope) {
                    return Err("stale_target".into());
                }
                self.scan(target, region, self.desktop_frame)?;
                self.deadline = Instant::now() + Duration::from_secs(3);
                uia::locate(&self.last, element, &probe::memo_start_time(), target).ok_or("stale_target")?
            }
        };
        let live = &self.store.get(found.handle).ok_or("stale_target")?.0;
        let verify = || -> Result<(), String> {
            if let Some((f, region)) = self.desktop
                && (f.owner != target || probe::foreground(region) != Some(f))
            {
                return Err("stale_target".into());
            }
            if let Some((scope, _)) = self.desktop {
                self.verify_ancestry(found.handle, scope)?;
            }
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
                    || live.CurrentHelpText().map_err(err("help"))?
                        != live.CachedHelpText().map_err(err("cached help"))?
                    || (self.desktop.is_some() && !live.CurrentIsOffscreen().is_ok_and(|v| !v.as_bool()))
                    || !live.CurrentIsEnabled().is_ok_and(|b| b.as_bool())
                {
                    return Err("stale_target".into());
                }
            }
            self.verify(found.handle, target)?;
            if self
                .desktop
                .is_some_and(|(f, region)| probe::foreground(region) != Some(f))
            {
                return Err("stale_target".into());
            }
            if self.foreground && !super::input::in_front(target) {
                return Err("off_target_window: drive target lost focus".into());
            }
            self.stop.check()
        };
        verify()?;
        let e = UiaElement {
            patterns: Self::patterns(live),
            control_type: found.control_type,
            is_password: found.is_password,
            ..Default::default()
        };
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
        // Only return the comparison, never a desktop field's previous
        // value. A failed read after posting must not be retried as stale.
        if let UiaAct::SetValue(expected) = &act
            && verify().is_ok()
        {
            // SAFETY: the live element passed identity and password checks.
            let same = unsafe {
                live.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .and_then(|p| p.CurrentValue())
                    .is_ok_and(|v| v.iter().copied().eq(expected.encode_utf16()))
            };
            if same && verify().is_ok() {
                return Ok("ax-value-verified");
            }
        }
        Ok(act.via())
    }
}

#[test]
fn huge_walk_stops_at_budget_and_honors_cancellation() {
    let deadline = Instant::now() + Duration::from_millis(400);
    let mut budget = MAX_NODES;
    let mut visited = 0;
    let complete = walk(
        0,
        &mut budget,
        deadline,
        || Ok(()),
        |n, child| Ok(((*n == 0 && child) || (*n > 0 && !child && *n < 10001)).then_some(n + 1)),
        |_, _| {
            visited += 1;
            Ok(true)
        },
    )
    .unwrap();
    assert!(!complete);
    assert_eq!(visited, MAX_NODES);
    let stop = StopToken::default();
    stop.stop();
    assert!(
        walk(
            0,
            &mut 1,
            deadline,
            || stop.check(),
            |_, _| unreachable!(),
            |_, _| unreachable!()
        )
        .is_err()
    );
    assert!(
        !walk(
            0,
            &mut 1,
            Instant::now(),
            || Ok(()),
            |_, _| unreachable!(),
            |_, _| unreachable!()
        )
        .unwrap()
    );
}

#[test]
fn desktop_control_center_must_be_inside_both_window_and_selected_display() {
    let scope = Foreground {
        owner: TargetBinding { pid: 1, start_time: 2 },
        window: 1,
        root: 1,
        bounds: [-500, 20, 500, 600],
    };
    let region = [-1000., 0., 1000., 800.];
    assert!(visible_center(scope, region, [-400, 100, 30, 20]));
    assert!(!visible_center(scope, region, [-10, 100, 20, 20]));
    assert!(!visible_center(scope, region, [-600, 100, 20, 20]));
    assert!(!visible_center(scope, region, [-400, 0, 20, 20]));
    assert!(!visible_center(scope, region, [-400, 100, 0, 20]));
}
