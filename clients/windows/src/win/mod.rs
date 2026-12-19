//! The real Windows backends. Compiled on Windows only; every decision they
//! make lives in the OS-neutral modules next to this one, tested on any OS.

pub mod ax;
pub mod capture;
pub mod input;
pub mod jpeg;
pub mod monitor;
pub(crate) mod overlay;
pub mod probe;

use powerdive_client_core::backend::Backends;
use powerdive_client_core::privacy::TargetBinding;
use powerdive_client_core::safety::StopToken;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetThreadDpiAwarenessContext,
    SetProcessDpiAwarenessContext, SetThreadDpiAwarenessContext,
};

use crate::winlist;

#[must_use]
pub struct ComGuard(std::marker::PhantomData<std::rc::Rc<()>>);
impl Drop for ComGuard {
    fn drop(&mut self) {
        // SAFETY: every successful CoInitializeEx, including S_FALSE, owns one thread-local reference.
        unsafe { CoUninitialize() }
    }
}
/// Once per session, on the thread that runs the session: per-monitor DPI
/// awareness (every coordinate is a physical pixel) and a COM apartment.
pub fn init() -> Result<ComGuard, String> {
    // SAFETY: process-wide settings, called before any window or COM object.
    unsafe {
        let dpi = DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2;
        // The shell may already have set a process context via its manifest.
        // Verify the effective session thread context in either case.
        let _ = SetProcessDpiAwarenessContext(dpi);
        if !AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), dpi).as_bool() {
            let _ = SetThreadDpiAwarenessContext(dpi);
            if !AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), dpi).as_bool() {
                return Err("Windows per-monitor DPI awareness v2 is unavailable".into());
            }
        }
        let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
        if hr.is_err() {
            return Err(format!("COM: {}", windows::core::Error::from(hr)));
        }
    }
    Ok(ComGuard(std::marker::PhantomData))
}

/// The app instance for `--private NAME`: the process of the topmost visible
/// window whose executable is NAME.exe.
pub fn find_target(name: &str) -> Result<TargetBinding, String> {
    winlist::find_target(&probe::windows(), name, &probe::image_path)
}

/// Capture, UI Automation, input and the process probe. `target` is the
/// bound instance in Private mode; None for full screen.
pub fn backends(target: Option<TargetBinding>) -> Result<Backends, String> {
    backends_with_stop(target, StopToken::default())
}

pub fn backends_with_stop(target: Option<TargetBinding>, stop: StopToken) -> Result<Backends, String> {
    session_backends(target, stop, false, Vec::new())
}

pub(crate) fn session_backends(
    target: Option<TargetBinding>,
    stop: StopToken,
    drive: bool,
    allowed: Vec<TargetBinding>,
) -> Result<Backends, String> {
    Ok(Backends {
        capture: Box::new(capture::WinCapture::new(target)?.with_stop(stop.clone())),
        ax: Box::new(
            ax::WinAx::new()?
                .with_stop(stop)
                .require_foreground(drive)
                .allow_apps(allowed.clone()),
        ),
        input: Box::new(input::WinInput::default().allow_apps(allowed)),
        probe: Box::new(probe::WinProbe),
    })
}
