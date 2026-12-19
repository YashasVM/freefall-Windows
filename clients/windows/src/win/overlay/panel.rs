//! A bounded, premultiplied BGRA surface and a click-through layered window.
//! Both are created, updated and destroyed only by the overlay thread.

use crate::win::probe;
use std::sync::OnceLock;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, CreateCompatibleDC,
    CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP, HDC, HGDIOBJ, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use super::board::Window;
use super::paint::Canvas;

const CLASS: windows::core::PCWSTR = w!("Powerdive.Guide.v1");

extern "system" fn proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // SAFETY: standard handling for messages not claimed by this class.
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

pub(super) fn pump() -> bool {
    let mut msg = MSG::default();
    // SAFETY: dispatch this thread's own queue only.
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_QUIT {
                return false;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    true
}

pub(super) struct Panel {
    hwnd: HWND,
    surface: Surface,
    protected: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ZAction {
    None,
    ShowOnly,
    Topmost,
    NoTopmost,
    After { hwnd: isize, demote: bool },
}

/// Pure z-order decision: keep the panel immediately above `target` and
/// strictly below any occluding window, never promoting a panel to topmost
/// above a non-topmost target.
fn z_order_plan(
    target_topmost: bool,
    prev: Option<(isize, bool)>,
    panel: isize,
    panel_topmost: bool,
    panel_visible: bool,
) -> ZAction {
    match prev {
        None if target_topmost => ZAction::Topmost,
        None => ZAction::NoTopmost,
        Some((h, _)) if h == panel => {
            if !target_topmost && panel_topmost {
                ZAction::NoTopmost
            } else if panel_visible {
                ZAction::None
            } else {
                ZAction::ShowOnly
            }
        }
        Some((_, true)) if !target_topmost => ZAction::NoTopmost,
        Some((h, _)) => ZAction::After {
            hwnd: h,
            demote: !target_topmost && panel_topmost,
        },
    }
}

impl Panel {
    pub fn new(w: &Window) -> Result<Self, String> {
        static REGISTERED: OnceLock<bool> = OnceLock::new();
        let surface = Surface::new(w)?;
        // SAFETY: register once for the process. The initial surface is
        // hidden, with no parent, owner, focus, activation or taskbar entry.
        unsafe {
            let instance = HINSTANCE(GetModuleHandleW(None).map_err(|e| e.to_string())?.0);
            if !REGISTERED.get_or_init(|| {
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(proc),
                    hInstance: instance,
                    lpszClassName: CLASS,
                    ..Default::default()
                }) != 0
            }) {
                return Err("overlay window class registration failed".into());
            }
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW,
                CLASS,
                w!("Powerdive Guide"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )
            .map_err(|e| format!("overlay window: {e}"))?;
            Ok(Self {
                hwnd,
                surface,
                protected: false,
            })
        }
    }

    pub fn canvas(&mut self, w: &Window) -> Result<Canvas<'_>, String> {
        if (self.surface.width, self.surface.height) != (w.clip[2] as i32, w.clip[3] as i32) {
            self.surface = Surface::new(w)?;
        }
        Canvas::new(self.surface.pixels(), w)
    }

    pub fn show(&mut self, w: &Window) -> Result<(), String> {
        self.upload(w)?;
        self.position(w)
    }

    pub fn float(&mut self, w: &Window) -> Result<(), String> {
        self.upload(w)?;
        // SAFETY: only our click-through, non-activating assistant HWND.
        unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            )
        }
        .map_err(|e| e.to_string())
    }

    pub(super) fn upload(&mut self, w: &Window) -> Result<(), String> {
        let pos = POINT {
            x: w.clip[0] as i32,
            y: w.clip[1] as i32,
        };
        let size = SIZE {
            cx: self.surface.width,
            cy: self.surface.height,
        };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
            BlendFlags: 0,
        };
        // SAFETY: UpdateLayeredWindow copies our selected bitmap before it
        // returns. The window is shown only after capture exclusion succeeds.
        unsafe {
            UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&pos),
                Some(&size),
                Some(self.surface.dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )
            .map_err(|e| format!("overlay surface: {e}"))?;
            if !self.protected {
                SetWindowDisplayAffinity(self.hwnd, WDA_EXCLUDEFROMCAPTURE)
                    .or_else(|_| SetWindowDisplayAffinity(self.hwnd, WDA_MONITOR))
                    .map_err(|e| format!("overlay capture exclusion: {e}"))?;
                let mut affinity = 0;
                GetWindowDisplayAffinity(self.hwnd, &mut affinity).map_err(|e| e.to_string())?;
                if affinity != WDA_EXCLUDEFROMCAPTURE.0 && affinity != WDA_MONITOR.0 {
                    return Err("overlay capture exclusion unavailable".into());
                }
                self.protected = true;
            }
        }
        Ok(())
    }

    /// Immediately above this HWND, below any occluding app. Never force a
    /// topmost overlay or attach the target's input queue to ours.
    pub fn position(&self, w: &Window) -> Result<(), String> {
        // SAFETY: no activation and no cross-thread send to the target.
        unsafe {
            let target = probe::hwnd(w.id);
            let topmost = |h| GetWindowLongPtrW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
            let prev = GetWindow(target, GW_HWNDPREV)
                .ok()
                .filter(|h| !h.0.is_null())
                .map(|h| (h.0 as isize, topmost(h)));
            let action = z_order_plan(
                topmost(target),
                prev,
                self.hwnd.0 as isize,
                topmost(self.hwnd),
                IsWindowVisible(self.hwnd).as_bool(),
            );
            let base = SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_NOOWNERZORDER;
            match action {
                ZAction::None => {}
                ZAction::ShowOnly => {
                    SetWindowPos(self.hwnd, None, 0, 0, 0, 0, base | SWP_SHOWWINDOW | SWP_NOZORDER)
                        .map_err(|e| format!("overlay position: {e}"))?;
                }
                ZAction::Topmost | ZAction::NoTopmost => {
                    SetWindowPos(
                        self.hwnd,
                        Some(if matches!(action, ZAction::Topmost) {
                            HWND_TOPMOST
                        } else {
                            HWND_NOTOPMOST
                        }),
                        0,
                        0,
                        0,
                        0,
                        base | SWP_SHOWWINDOW,
                    )
                    .map_err(|e| format!("overlay position: {e}"))?;
                }
                ZAction::After { hwnd, demote } => {
                    if demote {
                        SetWindowPos(self.hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, base)
                            .map_err(|e| format!("overlay position: {e}"))?;
                    }
                    SetWindowPos(self.hwnd, Some(probe::hwnd(hwnd)), 0, 0, 0, 0, base | SWP_SHOWWINDOW)
                        .map_err(|e| format!("overlay position: {e}"))?;
                }
            }
        }
        Ok(())
    }

    pub fn hide(&self) {
        // SAFETY: only the nonactivating panel on its creating thread.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }
}

impl Drop for Panel {
    fn drop(&mut self) {
        // SAFETY: the creating thread is the sole owner.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    data: *mut u8,
    width: i32,
    height: i32,
}

impl Surface {
    fn new(w: &Window) -> Result<Self, String> {
        let (width, height) = (w.clip[2] as i32, w.clip[3] as i32);
        if width <= 0 || height <= 0 || i64::from(width) * i64::from(height) > 16_777_216 {
            return Err("draw_limit: window too large".into());
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: 32-bit top-down pixels, stride width*4. No handle escapes
        // the creating thread. Restore the previously selected object on Drop.
        unsafe {
            let mut bits = std::ptr::null_mut();
            let bitmap =
                CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).map_err(|e| e.to_string())?;
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, bitmap.into());
            let surface = Self {
                bitmap,
                dc,
                old,
                data: bits.cast(),
                width,
                height,
            };
            if old.is_invalid() || bits.is_null() || dc.is_invalid() {
                return Err("overlay allocation failed".into());
            }
            Ok(surface)
        }
    }

    fn pixels(&mut self) -> &mut [u8] {
        // SAFETY: valid 32-bit DIB for the full lifetime of this borrow.
        unsafe { std::slice::from_raw_parts_mut(self.data, (self.width * self.height * 4) as usize) }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // SAFETY: owning thread. Never free the borrowed stock object.
        unsafe {
            let _ = SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn z_order_keeps_panel_below_occluders_and_never_promotes_above_normal_target() {
        const PANEL: isize = 100;
        const OTHER: isize = 200;
        const TASKBAR: isize = 300;
        // Normal target at top of normal band below a topmost taskbar: stay non-topmost.
        assert_eq!(
            z_order_plan(false, Some((TASKBAR, true)), PANEL, false, false),
            ZAction::NoTopmost
        );
        // Already immediately above normal target and visible: no Win32 call needed.
        assert_eq!(
            z_order_plan(false, Some((PANEL, false)), PANEL, false, true),
            ZAction::None
        );
        // Same position while hidden after a move: show without altering z-order.
        assert_eq!(
            z_order_plan(false, Some((PANEL, false)), PANEL, false, false),
            ZAction::ShowOnly
        );
        // Unrelated normal window occluding the target: sit strictly below it.
        assert_eq!(
            z_order_plan(false, Some((OTHER, false)), PANEL, false, true),
            ZAction::After {
                hwnd: OTHER,
                demote: false,
            }
        );
        // Target dropped out of topmost band while panel was still topmost: demote first.
        assert_eq!(
            z_order_plan(false, Some((OTHER, false)), PANEL, true, true),
            ZAction::After {
                hwnd: OTHER,
                demote: true,
            }
        );
        assert_eq!(
            z_order_plan(false, Some((PANEL, true)), PANEL, true, true),
            ZAction::NoTopmost
        );
        // No window above target: stay in normal band.
        assert_eq!(z_order_plan(false, None, PANEL, false, false), ZAction::NoTopmost);
        assert_eq!(z_order_plan(true, None, PANEL, false, false), ZAction::Topmost);
    }
}
