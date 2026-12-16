//! Windows.Graphics.Capture. Full screen (the default): one capture item for
//! the chosen monitor. Private mode (opt-in): one item per top-level window of
//! the bound app instance, composited on black; no window means no frame,
//! and a failed window capture means no frame (never a fallback to the
//! monitor). D3D11 staging readback, then JPEG through WIC.
//!
//! Capture sessions stay open between frames, so Windows keeps its yellow
//! capture border around what is being shared for the whole run: the
//! system's own live indicator, next to the client's disclosure line.

use std::collections::HashMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use windows::Foundation::TypedEventHandler;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};

use freefall_client_core::backend::{Capture, Frame};
use freefall_client_core::privacy::{CapturePlan, TargetBinding, WindowInfo};
use freefall_client_core::protocol::DisplayInfo;
use freefall_client_core::safety::StopToken;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;
use windows::core::{BOOL, Interface};

use super::jpeg::Jpeg;
use super::probe;
use crate::frame::{self, Bgra, Layer};
use crate::winlist;

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
const FIRST_FRAME_WAIT: Duration = Duration::from_secs(2);

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("capture: {what}: {e}")
}

struct D3d {
    // Drop the WinRT wrapper and immediate context before the underlying D3D11 device.
    winrt: IDirect3DDevice,
    context: ID3D11DeviceContext,
    device: ID3D11Device,
}

impl D3d {
    fn new() -> Result<D3d, String> {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        // SAFETY: out pointers are valid for the call.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .map_err(err("D3D11 device"))?;
        let device = device.ok_or("capture: no D3D11 device")?;
        let context = context.ok_or("capture: no D3D11 context")?;
        // The frame pools are free-threaded: Windows uses this device from its
        // capture thread while ours copies and maps on the immediate context.
        // The immediate context is not thread-safe on its own.
        let guard: ID3D11Multithread = context.cast().map_err(err("D3D11 multithread"))?;
        // SAFETY: a valid context; the call only sets a flag.
        let _ = unsafe { guard.SetMultithreadProtected(true) };
        let dxgi: IDXGIDevice = device.cast().map_err(err("DXGI device"))?;
        // SAFETY: a valid DXGI device.
        let winrt: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .and_then(|i| i.cast())
            .map_err(err("WinRT device"))?;
        Ok(D3d { winrt, context, device })
    }

    fn read(&self, texture: &ID3D11Texture2D, size: SizeInt32) -> Result<Bgra, String> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: valid out pointer; the staging texture is created, copied,
        // mapped and unmapped on this thread, and read only while mapped.
        unsafe {
            texture.GetDesc(&mut desc);
            if size.Width <= 0 || size.Height <= 0 || size.Width as u32 > desc.Width || size.Height as u32 > desc.Height
            {
                return Err("capture: incomplete surface after resize".into());
            }
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            desc.MiscFlags = 0;
            let mut staging: Option<ID3D11Texture2D> = None;
            self.device
                .CreateTexture2D(&desc, None, Some(&mut staging))
                .map_err(err("staging texture"))?;
            let staging = staging.ok_or("capture: no staging texture")?;
            self.context.CopyResource(&staging, texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(err("map"))?;
            let w = (size.Width.max(1) as u32).min(desc.Width);
            let h = (size.Height.max(1) as u32).min(desc.Height);
            let pitch = mapped.RowPitch as usize;
            let row = w as usize * 4;
            // D3D11 guarantees `pitch` bytes per row except the last, which
            // may end right after its pixels: never claim more than that.
            let img = if mapped.pData.is_null() || h == 0 || row == 0 || pitch < row {
                Err("capture: short texture readback".into())
            } else {
                let len = pitch * (h as usize - 1) + row;
                let bytes = std::slice::from_raw_parts(mapped.pData as *const u8, len);
                Bgra::from_rows(w, h, pitch, bytes)
            };
            self.context.Unmap(&staging, 0);
            img
        }
    }
}

struct Stream {
    // Drop session and frame pool before the capture item and WinCapture::d3d.
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    item: GraphicsCaptureItem,
    size: SizeInt32,
    closed: Arc<AtomicBool>,
    token: i64,
    last: Option<Bgra>,
}

impl Stream {
    fn open(d3d: &D3d, item: GraphicsCaptureItem) -> Result<Stream, String> {
        let size = item.Size().map_err(err("item size"))?;
        let pool =
            Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d.winrt, FORMAT, 2, size).map_err(err("frame pool"))?;
        let session = pool.CreateCaptureSession(&item).map_err(err("session"))?;
        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        let token = item
            .Closed(&TypedEventHandler::new(move |_, _| {
                flag.store(true, Ordering::Release);
                Ok(())
            }))
            .map_err(err("item closed handler"))?;
        let stream = Stream {
            session,
            pool,
            item,
            size,
            closed,
            token,
            last: None,
        };
        stream.session.StartCapture().map_err(err("start"))?;
        Ok(stream)
    }

    fn check(&self) -> Result<(), String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("capture: item closed".into());
        }
        Ok(())
    }

    fn latest(&mut self, d3d: &D3d, stop: &StopToken) -> Result<Bgra, String> {
        stop.check()?;
        self.check()?;
        let item_size = self.item.Size().map_err(err("item size"))?;
        if item_size.Width <= 0 || item_size.Height <= 0 {
            self.last = None;
            return Err("capture: empty surface".into());
        }
        if item_size != self.size {
            self.last = None;
            self.pool
                .Recreate(&d3d.winrt, FORMAT, 2, item_size)
                .map_err(err("recreate"))?;
            self.size = item_size;
        }
        let start = Instant::now();
        loop {
            stop.check()?;
            self.check()?;
            let mut newest = None;
            while let Ok(f) = self.pool.TryGetNextFrame() {
                if let Some(old) = newest.replace(f) {
                    let _ = old.Close();
                }
            }
            if let Some(f) = newest {
                let content = f.ContentSize().map_err(err("content size"))?;
                if content.Width <= 0 || content.Height <= 0 {
                    let _ = f.Close();
                    self.last = None;
                    return Err("capture: empty surface".into());
                }
                if content != self.size {
                    let _ = f.Close();
                    self.last = None;
                    self.pool
                        .Recreate(&d3d.winrt, FORMAT, 2, content)
                        .map_err(err("recreate"))?;
                    self.size = content;
                    if start.elapsed() < FIRST_FRAME_WAIT {
                        continue;
                    }
                    return Err("capture: resized frame did not arrive".into());
                }
                let surface = f.Surface().map_err(err("surface"))?;
                let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(err("surface access"))?;
                // SAFETY: the surface wraps a D3D11 texture on our device.
                let texture: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(err("texture"))?;
                let img = d3d.read(&texture, content);
                let _ = f.Close();
                let img = img?;
                self.check()?;
                self.last = Some(img.clone());
                return Ok(img);
            }
            if let Some(last) = &self.last {
                return Ok(last.clone());
            }
            if start.elapsed() >= FIRST_FRAME_WAIT {
                return Err("capture: no fresh frame from Windows.Graphics.Capture".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
        let _ = self.item.RemoveClosed(self.token);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Monitor {
    dpi: [u32; 2],
    handle: HMONITOR,
    /// `[left, top, right, bottom]`, physical pixels.
    rect: [i32; 4],
}

unsafe extern "system" fn collect_monitor(m: HMONITOR, _: HDC, _: *mut RECT, lparam: LPARAM) -> BOOL {
    // SAFETY: lparam is the &mut Vec<(HMONITOR, bool, RECT)> passed below.
    let out = unsafe { &mut *(lparam.0 as *mut Vec<(HMONITOR, bool, RECT)>) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: valid monitor handle from the enumeration and a sized struct.
    if unsafe { GetMonitorInfoW(m, &mut info) }.as_bool() {
        out.push((m, info.dwFlags & MONITORINFOF_PRIMARY != 0, info.rcMonitor));
    }
    BOOL(1)
}

/// Monitors, the primary first: display 1 is the primary monitor.
fn monitors() -> Vec<Monitor> {
    let mut found: Vec<(HMONITOR, bool, RECT)> = Vec::new();
    // SAFETY: the callback only pushes into `found`, which outlives the call.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(collect_monitor), LPARAM(&mut found as *mut _ as isize)) };
    found.sort_by_key(|(_, primary, r)| (!primary, r.left, r.top));
    found
        .into_iter()
        .map(|(handle, _, r)| {
            let (mut x, mut y) = (0, 0);
            // SAFETY: enumerated monitor and valid out pointers.
            unsafe { GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut x, &mut y) }.ok()?;
            Some(Monitor {
                handle,
                rect: [r.left, r.top, r.right, r.bottom],
                dpi: [x, y],
            })
        })
        .collect::<Option<_>>()
        .unwrap_or_default()
}

pub struct WinCapture {
    /// Open streams: monitors keyed by -(display id), windows by HWND.
    /// Dropped before `d3d` so WGC sessions/pools never outlive the D3D11 device.
    streams: HashMap<isize, Stream>,
    d3d: D3d,
    jpeg: Jpeg,
    monitors: Vec<Monitor>,
    /// Private mode: the bound app instance. None: full screen only.
    target: Option<TargetBinding>,
    stop: StopToken,
}

impl Drop for WinCapture {
    fn drop(&mut self) {
        self.streams.clear();
    }
}

impl WinCapture {
    pub fn new(target: Option<TargetBinding>) -> Result<WinCapture, String> {
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            return Err("capture: Windows.Graphics.Capture is not supported here (Windows 10 1903 or later)".into());
        }
        let monitors = monitors();
        if monitors.is_empty() {
            return Err("capture: no monitor".into());
        }
        Ok(WinCapture {
            streams: HashMap::new(),
            d3d: D3d::new()?,
            jpeg: Jpeg::new()?,
            monitors,
            target,
            stop: StopToken::default(),
        })
    }

    pub fn with_stop(mut self, stop: StopToken) -> Self {
        self.stop = stop;
        self
    }

    fn interop() -> Result<IGraphicsCaptureItemInterop, String> {
        windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(err("interop"))
    }

    fn monitor_stream(&mut self, display: u32) -> Result<(Bgra, [i32; 4]), String> {
        let m = *self
            .monitors
            .get(display.wrapping_sub(1) as usize)
            .ok_or("capture: unknown display")?;
        let key = -(display as isize);
        if !self.streams.contains_key(&key) {
            // SAFETY: a monitor handle from EnumDisplayMonitors.
            let item: GraphicsCaptureItem =
                unsafe { Self::interop()?.CreateForMonitor(m.handle) }.map_err(err("monitor item"))?;
            self.streams.insert(key, Stream::open(&self.d3d, item)?);
        }
        let d3d = &self.d3d;
        let img = match self.streams.get_mut(&key).unwrap().latest(d3d, &self.stop) {
            Ok(img) => img,
            Err(error) => {
                self.streams.remove(&key);
                return Err(error);
            }
        };
        Ok((img, m.rect))
    }

    fn window_image(&mut self, hwnd: isize) -> Result<Bgra, String> {
        if !self.streams.contains_key(&hwnd) {
            // SAFETY: a top-level window handle of the bound target, checked by the caller.
            let item: GraphicsCaptureItem =
                unsafe { Self::interop()?.CreateForWindow(probe::hwnd(hwnd)) }.map_err(err("window item"))?;
            self.streams.insert(hwnd, Stream::open(&self.d3d, item)?);
        }
        let d3d = &self.d3d;
        match self.streams.get_mut(&hwnd).unwrap().latest(d3d, &self.stop) {
            Ok(img) => Ok(img),
            Err(error) => {
                self.streams.remove(&hwnd);
                Err(error)
            }
        }
    }

    fn encode(&self, img: Bgra, owner: Option<TargetBinding>) -> Result<Frame, String> {
        let img = frame::downscale(img, frame::MAX_WIDTH);
        Ok(Frame {
            jpeg: self.jpeg.encode(&img)?,
            width: img.width,
            height: img.height,
            owner,
        })
    }
}

fn intersect(a: [f64; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    let x1 = a[0].max(b[0]);
    let y1 = a[1].max(b[1]);
    let x2 = (a[0] + a[2]).min(b[0] + b[2]);
    let y2 = (a[1] + a[3]).min(b[1] + b[3]);
    (x2 > x1 && y2 > y1).then_some([x1, y1, x2 - x1, y2 - y1])
}

type CapturedWindow = (isize, [f64; 4], [f64; 4]);

/// The plan contains one clipped rectangle per visible window, topmost first.
/// Rebuild that exact list rather than treating other windows' overlapping
/// rectangles as substitutes for a missing window.
fn private_layers(
    windows: &[(isize, WindowInfo)],
    target: TargetBinding,
    bounds: [f64; 4],
    keep: &[[f64; 4]],
) -> Result<Vec<CapturedWindow>, String> {
    let layers: Vec<_> = winlist::paint_order(windows, target)
        .into_iter()
        .filter_map(|(hwnd, rect)| intersect(rect, bounds).map(|clip| (hwnd, rect, clip)))
        .collect();
    if layers.is_empty() || !layers.iter().rev().map(|w| w.2).eq(keep.iter().copied()) {
        return Err("capture: target windows changed while planning".into());
    }
    Ok(layers)
}

fn verify_window(hwnd: isize, target: TargetBinding) -> Result<(), String> {
    let (pid, root) = probe::owner_of(probe::hwnd(hwnd));
    if pid != target.pid || probe::pid_of(probe::hwnd(root)) != pid || probe::start_time(pid) != Some(target.start_time)
    {
        return Err("capture: a window changed owner".into());
    }
    Ok(())
}

impl Capture for WinCapture {
    fn validate_layout(&self) -> Result<(), String> {
        self.stop.check()?;
        if monitors() != self.monitors {
            return Err("display layout changed, restart sharing".into());
        }
        Ok(())
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        // Per-monitor DPI aware: points are physical pixels on Windows.
        self.monitors
            .iter()
            .enumerate()
            .map(|(i, m)| DisplayInfo {
                id: i as u32 + 1,
                width_pt: (m.rect[2] - m.rect[0]) as f64,
                height_pt: (m.rect[3] - m.rect[1]) as f64,
                scale: 1.0,
                origin: [m.rect[0] as f64, m.rect[1] as f64],
            })
            .collect()
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        let m = self.monitors.get(display.checked_sub(1)? as usize)?;
        Some([
            m.rect[0] as f64,
            m.rect[1] as f64,
            (m.rect[2] - m.rect[0]) as f64,
            (m.rect[3] - m.rect[1]) as f64,
        ])
    }

    fn windows(&self) -> Vec<WindowInfo> {
        probe::windows().into_iter().map(|(_, w)| w).collect()
    }

    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        self.validate_layout()?;
        let bounds = self.display_bounds(display).ok_or("capture: unknown display")?;
        let Some(keep) = &plan.keep else {
            if self.target.is_some() || plan.region != bounds {
                return Err("capture: invalid full-screen plan".into());
            }
            let (img, rect) = self.monitor_stream(display)?;
            if [img.width as f64, img.height as f64] != [bounds[2], bounds[3]] {
                return Err("capture: monitor size changed".into());
            }
            let img = frame::crop(&img, [rect[0] as f64, rect[1] as f64], plan.region)?;
            let frame = self.encode(img, None)?;
            self.validate_layout()?;
            self.streams[&-(display as isize)].check()?;
            return Ok(frame);
        };
        let target = self.target.ok_or("capture: Private mode without a bound target")?;
        let wanted = match private_layers(&probe::windows(), target, bounds, keep) {
            Ok(wanted) => wanted,
            Err(error) => {
                self.streams.clear();
                return Err(error);
            }
        };
        self.streams.retain(|k, _| wanted.iter().any(|(h, _, _)| h == k));
        let mut images = Vec::with_capacity(wanted.len());
        for &(hwnd, rect, part) in &wanted {
            verify_window(hwnd, target)?;
            let img = self.window_image(hwnd)?;
            verify_window(hwnd, target)?;
            images.push((img, rect, part));
        }
        let layers: Vec<Layer> = images
            .iter()
            .map(|(image, rect, part)| Layer {
                image,
                origin: [rect[0], rect[1]],
                keep: *part,
            })
            .collect();
        let img = frame::composite(plan.region, &layers);
        let frame = self.encode(img, Some(target))?;
        self.validate_layout()?;
        if private_layers(&probe::windows(), target, bounds, keep)? != wanted {
            return Err("capture: a private window was replaced".into());
        }
        for (hwnd, _, _) in wanted {
            self.streams[&hwnd].check()?;
            verify_window(hwnd, target)?;
        }
        Ok(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_layers_reject_a_lost_or_replaced_window_even_when_rectangles_overlap() {
        let target = TargetBinding { pid: 4, start_time: 10 };
        let bounds = [-1920.0, -300.0, 1920.0, 1080.0];
        let front = WindowInfo {
            owner: target,
            rect: [-60.0, 10.0, 80.0, 100.0],
            on_screen: true,
        };
        let back = WindowInfo {
            owner: target,
            rect: [-120.0, 0.0, 120.0, 120.0],
            on_screen: true,
        };
        let keep = [[-60.0, 10.0, 60.0, 100.0], back.rect];
        let mut windows = [(12, front), (13, back)];
        let layers = private_layers(&windows, target, bounds, &keep).unwrap();
        assert_eq!(layers.iter().map(|l| l.0).collect::<Vec<_>>(), [13, 12]);
        windows[0].1.owner.start_time += 1;
        assert!(private_layers(&windows, target, bounds, &keep).is_err());
        windows[0].1.owner = target;
        windows[0].0 = 14;
        assert_ne!(private_layers(&windows, target, bounds, &keep).unwrap(), layers);
        windows[1].1.on_screen = false;
        assert!(private_layers(&windows, target, bounds, &keep).is_err());
    }
}
