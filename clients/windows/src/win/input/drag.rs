//! Expand one complete drag locally. drive_checked owns every down/up and
//! releases held records on refusal, including during the hover wait.
use super::*;
mod explorer;
use PlannedEvent::*;
use powerdive_client_core::lines::Button::Left;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{HMONITOR, MONITOR_DEFAULTTONULL, MonitorFromPoint};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::WindowsAndMessaging::{
    CURSORINFO, GA_ROOT, GetAncestor, GetCursorInfo, GetWindowRect, IDC_NO, LoadCursorW, SM_CXDRAG, SM_CYDRAG,
};

#[derive(PartialEq)]
pub(super) struct Hit {
    window: HWND,
    root: HWND,
    process: TargetBinding,
    bounds: RECT,
    root_bounds: RECT,
    monitor: HMONITOR,
}
impl Hit {
    pub(super) fn at(p: POINT) -> Result<Self, String> {
        // SAFETY: read-only queries with initialized stack outputs.
        unsafe {
            let monitor = MonitorFromPoint(p, MONITOR_DEFAULTTONULL);
            let window = WindowFromPoint(p);
            let root = GetAncestor(window, GA_ROOT);
            if monitor.0.is_null() || window.0.is_null() || root.0.is_null() || !IsWindowEnabled(root).as_bool() {
                return Err("off_target_window: unavailable pointer target".into());
            }
            let pid = probe::pid_of(window);
            let process = TargetBinding {
                pid,
                start_time: probe::start_time(pid).ok_or("input: cannot identify pointer target")?,
            };
            let mut bounds = RECT::default();
            let mut root_bounds = RECT::default();
            GetWindowRect(window, &mut bounds).map_err(err("pointer bounds"))?;
            GetWindowRect(root, &mut root_bounds).map_err(err("window bounds"))?;
            Ok(Self {
                window,
                root,
                process,
                bounds,
                root_bounds,
                monitor,
            })
        }
    }
    pub(super) fn verify(&self, p: POINT) -> Result<(), String> {
        if Self::at(p)? != *self {
            return Err("off_target_window: pointer target changed".into());
        }
        Ok(())
    }
}

fn samples(a: POINT, b: POINT, threshold: [i32; 2]) -> Result<Vec<PlannedEvent>, String> {
    let dx = a.x.abs_diff(b.x) as f64;
    let dy = a.y.abs_diff(b.y) as f64;
    let activation = ((threshold[0].max(1) as f64 + 1.) / dx).min((threshold[1].max(1) as f64 + 1.) / dy);
    if activation > 1. {
        return Err("input: drag shorter than system threshold".into());
    }
    let movement = |p: POINT| MouseMove {
        x: p.x.into(),
        y: p.y.into(),
    };
    let mut plan = vec![movement(a), MouseDown { button: Left }, Sleep { ms: 16 }];
    let count = (dx.hypot(dy) / 48.).ceil().clamp(6., 24.) as usize;
    for i in 0..=count {
        let t = activation + (1. - activation) * i as f64 / count as f64;
        let axis = |x: i32, y: i32| (x as f64 + (y as f64 - x as f64) * t).round() as i32;
        plan.push(movement(POINT {
            x: axis(a.x, b.x),
            y: axis(a.y, b.y),
        }));
        plan.push(Sleep {
            ms: if i == count { 100 } else { 10 },
        });
    }
    plan.push(MouseUp { button: Left });
    Ok(plan)
}

pub(super) struct Drag {
    pub events: Vec<PlannedEvent>,
    explorer: Option<explorer::Source>,
    source: Hit,
    destination: Hit,
    start: POINT,
    end: POINT,
    expected: POINT,
    initial_front: HWND,
    pressed: bool,
}

impl Drag {
    pub fn prepare(events: &[PlannedEvent], held: &Held, initial_front: HWND) -> Result<Option<Self>, String> {
        let [
            MouseMove { x, y },
            MouseDown { button: Left },
            MouseMove { x: u, y: v },
            MouseUp { button: Left },
        ] = events
        else {
            return Ok(None);
        };
        if held.names().len() != held.keys().len() || mouse_busy() {
            return Err("input: mouse already held".into());
        }
        let start = POINT {
            x: x.floor() as i32,
            y: y.floor() as i32,
        };
        let end = POINT {
            x: u.floor() as i32,
            y: v.floor() as i32,
        };
        // SAFETY: read-only system metrics.
        let threshold = unsafe { [GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)] };
        let expected = cursor()?;
        let source = Hit::at(start)?;
        let destination = Hit::at(end)?;
        probe::check_input_access(destination.process.pid)?;
        Ok(Some(Self {
            events: samples(start, end, threshold)?,
            explorer: explorer::Source::prepare(&source, &destination, start)?,
            source,
            destination,
            start,
            end,
            expected,
            initial_front,
            pressed: false,
        }))
    }
    /// Ask the Explorer OLE source to cancel before releasing the owned button.
    /// Never inject Escape into an unrelated foreground app or a user shortcut.
    pub fn cancel_explorer(&self, held: &Held) {
        if self.explorer.is_none() || !self.pressed || held.names().len() == held.keys().len() {
            return;
        }
        // SAFETY: read-only checks of the input state and original window.
        unsafe {
            if GetForegroundWindow() != self.source.root
                || GetAsyncKeyState(0x1b) < 0
                || keys::MODIFIER_VKS.iter().any(|vk| GetAsyncKeyState(*vk as i32) < 0)
                || probe::start_time(self.source.process.pid) != Some(self.source.process.start_time)
                || probe::pid_of(self.source.root) != self.source.process.pid
            {
                return;
            }
        }
        let up = Record::Key {
            vk: 0x1b,
            scan: 0,
            flags: keys::KEYEVENTF_KEYUP,
        };
        if send(&[
            Record::Key {
                vk: 0x1b,
                scan: 0,
                flags: 0,
            },
            up.clone(),
        ]) == 1
        {
            send(&[up]);
        }
    }
    pub fn check(&mut self, batch: &[PlannedEvent]) -> Result<(), String> {
        let [event] = batch else { return Ok(()) };
        if cursor()? != self.expected {
            return Err("input: drag cursor changed".into());
        }
        if matches!(event, MouseDown { .. })
            && let Some(item) = &self.explorer
        {
            self.source.verify(self.start)?;
            item.verify(self.source.process.pid, self.start)?;
            if cursor()? != self.start {
                return Err("input: drag cursor changed".into());
            }
        }
        // SAFETY: foreground and cursor queries only.
        let front = unsafe { GetForegroundWindow() };
        if front != self.initial_front
            && !(self.pressed && (front == self.source.root || front == self.destination.root))
        {
            return Err("off_target_window: unexpected foreground during drag".into());
        }
        if !self.pressed && mouse_busy() {
            return Err("input: mouse already held".into());
        }
        self.source.verify(self.start)?;
        self.destination.verify(self.end)?;
        match event {
            MouseMove { x, y } => {
                self.expected = POINT {
                    x: *x as i32,
                    y: *y as i32,
                }
            }
            MouseDown { .. } => self.pressed = true,
            MouseUp { .. } => {
                // A standard forbidden cursor vetoes a drop. Custom cursors
                // cannot establish success; the caller must verify the result.
                let mut info = CURSORINFO {
                    cbSize: size_of::<CURSORINFO>() as u32,
                    ..Default::default()
                };
                unsafe {
                    GetCursorInfo(&mut info).map_err(err("drop feedback"))?;
                    if info.hCursor == LoadCursorW(None, IDC_NO).map_err(err("forbidden cursor"))? {
                        return Err("input: destination rejects drop".into());
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn activation_and_hover() {
        let a = POINT { x: -100, y: 0 };
        assert!(samples(a, POINT { x: -96, y: 4 }, [4, 4]).is_err());
        let plan = samples(a, POINT { x: 900, y: 0 }, [4, 4]).unwrap();
        assert_eq!(plan[3], MouseMove { x: -95., y: 0. });
        assert_eq!(
            &plan[plan.len() - 3..],
            &[
                MouseMove { x: 900., y: 0. },
                Sleep { ms: 100 },
                MouseUp { button: Left }
            ]
        );
    }
    #[test]
    fn interruption_at_every_dispatch_boundary() {
        let plan = samples(POINT::default(), POINT { x: 500, y: 0 }, [4, 4]).unwrap();
        for stop in 0..100 {
            let mut held = Held::default();
            let mut checks = 0;
            let mut buttons = Vec::new();
            let result = keys::drive_checked(
                &plan,
                [0, 0, 1024, 768],
                &|_| None,
                &mut held,
                &mut |records| {
                    for record in records {
                        if let Record::Mouse { flags, .. } = record {
                            if flags & keys::MOUSEEVENTF_MOVE == 0 {
                                buttons.push(*flags)
                            }
                        }
                    }
                    records.len()
                },
                &mut |_| {},
                &mut |_, _| {
                    checks += 1;
                    if checks == stop { Err("cancel".into()) } else { Ok(()) }
                },
            );
            assert!(held.is_empty());
            assert!(buttons.is_empty() || buttons == [2, 4]);
            assert_eq!(result.is_err(), stop > 0 && stop <= checks);
        }
    }
}
