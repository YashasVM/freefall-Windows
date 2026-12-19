//! The user-input monitor: WH_KEYBOARD_LL and WH_MOUSE_LL on a thread of its
//! own with a message loop. Every event is passed on (CallNextHookEx); a copy
//! goes to the session through a channel, via [`crate::hooks`]. Esc twice
//! stops everything; other user input while the agent works takes over.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use powerdive_client_core::safety::{Decision, InputArbiter, StopToken, UserEvent, UserEventKind};
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, KillTimer, MSG, MSLLHOOKSTRUCT,
    PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetTimer, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx,
    WH_KEYBOARD_LL, WH_MOUSE_LL, WM_QUIT,
};

use crate::hooks::{self, Pumped};

// Low-level callbacks run on the installing thread. A retiring worker must
// never forward stale events to the next session's monitor.
struct Sink {
    events: SyncSender<UserEvent>,
    movement: SyncSender<UserEvent>,
    stop: StopToken,
    arbiter: InputArbiter,
    clicks: Option<std::sync::mpsc::SyncSender<Click>>,
}

pub(crate) type Click = (i32, i32, bool);

thread_local! {
    static SINK: RefCell<Option<Sink>> = const { RefCell::new(None) };
}
static CLOCK: OnceLock<Instant> = OnceLock::new();

fn now() -> f64 {
    CLOCK.get_or_init(Instant::now).elapsed().as_secs_f64()
}

fn forward(e: Option<UserEvent>) {
    let Some(e) = e else { return };
    SINK.with_borrow_mut(|sink| {
        if let Some(sink) = sink {
            if sink.arbiter.observe(e, false) == Decision::KillAll {
                // Make the second Escape visible inside WGC, UIA and waits
                // even when the main session loop is busy.
                sink.stop.stop();
            }
            if e.kind == UserEventKind::MouseMove {
                let _ = sink.movement.try_send(e);
            } else if sink.events.try_send(e).is_err() {
                // Losing non-motion events would compromise takeover detection.
                sink.stop.stop();
            }
        }
    });
}

unsafe extern "system" fn keyboard(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lparam points to a KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        forward(hooks::keyboard(wparam.0 as u32, k.vkCode, k.dwExtraInfo, now()));
    }
    // SAFETY: always pass the event on; the monitor never swallows input.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lparam points to an MSLLHOOKSTRUCT.
        let m = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        if m.dwExtraInfo != crate::keys::EXTRA_INFO
            && matches!(wparam.0 as u32, hooks::WM_LBUTTONDOWN | hooks::WM_RBUTTONDOWN)
        {
            SINK.with_borrow(|s| {
                if let Some(tx) = s.as_ref().and_then(|s| s.clicks.as_ref()) {
                    let _ = tx.try_send((m.pt.x, m.pt.y, wparam.0 as u32 == hooks::WM_RBUTTONDOWN));
                }
            });
        }
        forward(hooks::mouse(wparam.0 as u32, m.dwExtraInfo, now()));
    }
    // SAFETY: as above.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

pub struct Monitor {
    rx: Receiver<UserEvent>,
    movement: Receiver<UserEvent>,
    exit: StopToken,
    thread: u32,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Monitor {
    /// Install both hooks. One monitor per process.
    pub fn start() -> Result<Monitor, String> {
        Self::start_with_stop(StopToken::default())
    }

    pub fn start_with_stop(stop: StopToken) -> Result<Monitor, String> {
        Self::start_session(stop, None)
    }

    pub(crate) fn start_session(
        stop: StopToken,
        clicks: Option<std::sync::mpsc::SyncSender<Click>>,
    ) -> Result<Monitor, String> {
        let (tx, rx) = sync_channel(256);
        let (movement_tx, movement) = sync_channel(16);
        let exit = StopToken::default();
        let quitting = exit.clone();
        now();
        let (ready_tx, ready_rx) = sync_channel::<Result<u32, String>>(0);
        let worker = std::thread::Builder::new()
            .name("powerdive-input-monitor".into())
            .spawn(move || {
                SINK.set(Some(Sink {
                    events: tx,
                    movement: movement_tx,
                    stop: stop.clone(),
                    arbiter: InputArbiter::new(),
                    clicks,
                }));
                // SAFETY: hooks are installed and removed on this thread, which
                // runs the message loop they need.
                unsafe {
                    let module = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
                    let kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0);
                    let ms = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), module, 0);
                    let (kb, ms) = match (kb, ms) {
                        (Ok(kb), Ok(ms)) => (kb, ms),
                        (kb, ms) => {
                            if let Ok(h) = kb {
                                let _ = UnhookWindowsHookEx(h);
                            }
                            if let Ok(h) = ms {
                                let _ = UnhookWindowsHookEx(h);
                            }
                            let _ = ready_tx.send(Err("monitor: cannot install the low-level hooks".into()));
                            return;
                        }
                    };
                    let mut msg = MSG::default();
                    // Create the queue before the caller can request WM_QUIT.
                    let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                    // Periodic wakeup bounds teardown even if posting WM_QUIT fails.
                    let timer = SetTimer(None, 0, 250, None);
                    if timer == 0 {
                        let _ = ready_tx.send(Err("monitor: cannot create shutdown timer".into()));
                    } else if ready_tx.send(Ok(GetCurrentThreadId())).is_ok() {
                        while quitting.check().is_ok() {
                            match hooks::pumped(GetMessageW(&mut msg, None, 0, 0).0) {
                                Pumped::Message => {
                                    let _ = TranslateMessage(&msg);
                                    DispatchMessageW(&msg);
                                }
                                Pumped::Quit => break,
                                Pumped::Failed => {
                                    // Never spin on -1: end the loop and stop the session.
                                    stop.stop();
                                    break;
                                }
                            }
                        }
                    }
                    if timer != 0 {
                        let _ = KillTimer(None, timer);
                    }
                    let _ = UnhookWindowsHookEx(kb);
                    let _ = UnhookWindowsHookEx(ms);
                }
            })
            .map_err(|e| format!("monitor: {e}"))?;
        let thread = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "monitor: hook thread did not start")??;
        Ok(Monitor {
            rx,
            movement,
            exit,
            thread,
            worker: Some(worker),
        })
    }

    /// Everything the user did since the last call. If the hook thread died,
    /// Esc twice can no longer be seen: report it as pressed (fail-safe).
    pub fn drain(&self) -> Vec<UserEvent> {
        let mut events: Vec<UserEvent> = self.rx.try_iter().take(256).collect();
        events.extend(self.movement.try_iter().take(16));
        events.sort_by(|a, b| a.t.total_cmp(&b.t));
        if self.worker.as_ref().is_some_and(|w| w.is_finished()) {
            events.extend(hooks::hooks_lost(now()));
        }
        events
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        // SAFETY: the bound thread owns both hooks and its message queue.
        self.exit.stop();
        if let Some(worker) = self.worker.take() {
            for _ in 0..10 {
                if worker.is_finished()
                    || unsafe { PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0)) }.is_ok()
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = worker.join();
        }
    }
}

#[test]
fn movement_flood_cannot_displace_clicks_or_escape() {
    let (events, rx) = sync_channel(3);
    let (movement, moves) = sync_channel(16);
    let stop = StopToken::default();
    SINK.set(Some(Sink {
        events,
        movement,
        stop: stop.clone(),
        arbiter: InputArbiter::new(),
        clicks: None,
    }));
    let emit = |kind, t| forward(Some(UserEvent { kind, tag: 0, t }));
    for i in 0..1000 {
        emit(UserEventKind::MouseMove, i as f64 / 1000.);
    }
    emit(UserEventKind::MouseDown, 1.);
    emit(UserEventKind::KeyDown { escape: true }, 1.1);
    emit(UserEventKind::KeyDown { escape: true }, 1.2);
    SINK.set(None);
    assert_eq!(moves.try_iter().count(), 16);
    assert_eq!(rx.try_recv().unwrap().kind, UserEventKind::MouseDown);
    assert_eq!(rx.try_iter().count(), 2);
    assert!(stop.stopped());
}
