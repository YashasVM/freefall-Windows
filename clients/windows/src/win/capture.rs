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

use powerdive_client_core::backend::{Capture, Frame};
use powerdive_client_core::privacy::{CapturePlan, TargetBinding, WindowInfo};
use powerdive_client_core::protocol::DisplayInfo;
use powerdive_client_core::safety::StopToken;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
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
    staging: Option<(D3D11_TEXTURE2D_DESC, ID3D11Texture2D)>,
}

fn create_device<T>(mut create: impl FnMut(D3D_DRIVER_TYPE) -> Result<T, String>) -> Result<T, String> {
    create(D3D_DRIVER_TYPE_HARDWARE)
        .or_else(|hardware| create(D3D_DRIVER_TYPE_WARP).map_err(|warp| format!("{hardware}; WARP fallback: {warp}")))
}

impl D3d {
    fn new() -> Result<D3d, String> {
        create_device(Self::create)
    }
    fn create(driver: D3D_DRIVER_TYPE) -> Result<Self, String> {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        // SAFETY: out pointers are valid for the call.
        unsafe {
            D3D11CreateDevice(
                None,
                driver,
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
        Ok(D3d {
            winrt,
            context,
            device,
            staging: None,
        })
    }

    fn read(&mut self, texture: &ID3D11Texture2D, size: SizeInt32) -> Result<Bgra, String> {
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
            if self.staging.as_ref().is_none_or(|(d, _)| *d != desc) {
                let mut staging: Option<ID3D11Texture2D> = None;
                self.device
                    .CreateTexture2D(&desc, None, Some(&mut staging))
                    .map_err(err("staging texture"))?;
                let staging = staging.ok_or("capture: no staging texture")?;
                self.staging = Some((desc, staging));
            }
            let staging = &self.staging.as_ref().unwrap().1;
            self.context.CopyResource(staging, texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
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
            self.context.Unmap(staging, 0);
            img
        }
    }
}

// WGC SystemRelativeTime is QPC expressed in 100 ns units.
fn qpc_ticks() -> Result<i64, String> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn QueryPerformanceCounter(value: *mut i64) -> BOOL;
        fn QueryPerformanceFrequency(value: *mut i64) -> BOOL;
    }
    let (mut value, mut frequency) = (0, 0);
    // SAFETY: each function fills one writable LARGE_INTEGER.
    unsafe {
        if !QueryPerformanceFrequency(&mut frequency).as_bool()
            || frequency <= 0
            || !QueryPerformanceCounter(&mut value).as_bool()
        {
            return Err("capture: performance counter unavailable".into());
        }
    }
    Ok((i128::from(value) * 10_000_000 / i128::from(frequency)) as i64)
}
fn fresh(stamp: i64, requested: i64, last: Option<i64>) -> bool {
    stamp >= requested && last.is_none_or(|previous| stamp > previous)
}

struct Stream {
    // Drop session and frame pool before the capture item and WinCapture::d3d.
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    item: GraphicsCaptureItem,
    size: SizeInt32,
    closed: Arc<AtomicBool>,
    token: i64,
    last_timestamp: Option<i64>,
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
            last_timestamp: None,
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

    fn latest(&mut self, d3d: &mut D3d, stop: &StopToken, requested: i64) -> Result<Bgra, String> {
        stop.check()?;
        self.check()?;
        let item_size = self.item.Size().map_err(err("item size"))?;
        if item_size.Width <= 0 || item_size.Height <= 0 {
            self.last_timestamp = None;
            return Err("capture: empty surface".into());
        }
        if item_size != self.size {
            self.last_timestamp = None;
            self.pool
                .Recreate(&d3d.winrt, FORMAT, 2, item_size)
                .map_err(err("recreate"))?;
            self.size = item_size;
        }
        let start = Instant::now();
        let mut refreshed = false;
        loop {
            stop.check()?;
            self.check()?;
            let mut newest = None;
            for _ in 0..2 {
                let Ok(f) = self.pool.TryGetNextFrame() else {
                    break;
                };
                let stamp = f.SystemRelativeTime().map_err(err("frame timestamp"))?.Duration;
                if !fresh(stamp, requested, self.last_timestamp) {
                    let _ = f.Close();
                    continue;
                }
                if let Some((old, _)) = newest.replace((f, stamp)) {
                    let _ = old.Close();
                }
            }
            if let Some((f, stamp)) = newest {
                let content = f.ContentSize().map_err(err("content size"))?;
                if content.Width <= 0 || content.Height <= 0 {
                    let _ = f.Close();
                    self.last_timestamp = None;
                    return Err("capture: empty surface".into());
                }
                if content != self.size {
                    let _ = f.Close();
                    self.last_timestamp = None;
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
                self.last_timestamp = Some(stamp);
                return Ok(img);
            }
            // SAFETY: query the device that owns this pool.
            unsafe { d3d.device.GetDeviceRemovedReason() }.map_err(err("device removed"))?;
            // Static desktops may stop publishing when nothing changes.
            // Ask for a new initial surface once instead of reusing old pixels.
            if !refreshed && start.elapsed() >= Duration::from_millis(150) {
                self.pool
                    .Recreate(&d3d.winrt, FORMAT, 2, self.size)
                    .map_err(err("refresh pool"))?;
                refreshed = true;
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
    dpi: Option<[u32; 2]>,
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
fn same_monitor(a: &Monitor, b: &Monitor) -> bool {
    a.handle == b.handle && a.rect == b.rect && a.dpi.zip(b.dpi).is_none_or(|(x, y)| x == y)
}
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
            let dpi = unsafe { GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut x, &mut y) }
                .ok()
                .filter(|_| x > 0 && y > 0)
                .map(|_| [x, y]);
            Monitor {
                handle,
                rect: [r.left, r.top, r.right, r.bottom],
                dpi,
            }
        })
        .collect()
}

/// Same enumeration and physical coordinate system as capture. The snapshot
/// binds a reviewed display to its layout, including negative origins and DPI.
pub type DisplayLayout = Vec<([i32; 4], Option<[u32; 2]>, usize)>;
pub fn display_layout() -> DisplayLayout {
    monitors()
        .into_iter()
        .map(|m| (m.rect, m.dpi, m.handle.0 as usize))
        .collect()
}

fn combined_bounds(monitors: &[Monitor]) -> Option<[f64; 4]> {
    if monitors.len() < 2 {
        return None;
    }
    let [left, top, right, bottom] = monitors
        .iter()
        .map(|m| m.rect)
        .reduce(|a, b| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])])?;
    let width = right.checked_sub(left)?;
    let height = bottom.checked_sub(top)?;
    // Reject sparse or pathological layouts before allocating a desktop image.
    if width <= 0 || height <= 0 || i64::from(width) * i64::from(height) > 40_000_000 {
        return None;
    }
    Some([left.into(), top.into(), width.into(), height.into()])
}

pub struct WinCapture {
    /// Open streams: monitors keyed by -(display id), windows by HWND.
    /// Dropped before `d3d` so WGC sessions/pools never outlive the D3D11 device.
    streams: HashMap<isize, Stream>,
    d3d: D3d,
    jpeg: Jpeg,
    encode_us: u64,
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
            encode_us: 0,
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
        let requested = qpc_ticks()?;
        let key = -(display as isize);
        if !self.streams.contains_key(&key) {
            // SAFETY: a monitor handle from EnumDisplayMonitors.
            let item: GraphicsCaptureItem =
                unsafe { Self::interop()?.CreateForMonitor(m.handle) }.map_err(err("monitor item"))?;
            self.streams.insert(key, Stream::open(&self.d3d, item)?);
        }
        let d3d = &mut self.d3d;
        let img = match self.streams.get_mut(&key).unwrap().latest(d3d, &self.stop, requested) {
            Ok(img) => img,
            Err(error) => {
                self.streams.remove(&key);
                return Err(error);
            }
        };
        Ok((img, m.rect))
    }

    fn window_image(&mut self, hwnd: isize) -> Result<Bgra, String> {
        let requested = qpc_ticks()?;
        if !self.streams.contains_key(&hwnd) {
            // SAFETY: a top-level window handle of the bound target, checked by the caller.
            let item: GraphicsCaptureItem =
                unsafe { Self::interop()?.CreateForWindow(probe::hwnd(hwnd)) }.map_err(err("window item"))?;
            self.streams.insert(hwnd, Stream::open(&self.d3d, item)?);
        }
        let d3d = &mut self.d3d;
        match self.streams.get_mut(&hwnd).unwrap().latest(d3d, &self.stop, requested) {
            Ok(img) => Ok(img),
            Err(error) => {
                self.streams.remove(&hwnd);
                Err(error)
            }
        }
    }

    fn encode(&mut self, img: Bgra, owner: Option<TargetBinding>) -> Result<Frame, String> {
        let began = Instant::now();
        let img = frame::downscale(img, frame::MAX_WIDTH);
        let jpeg = self.jpeg.encode(&img)?;
        self.encode_us = began.elapsed().as_micros() as u64;
        Ok(Frame {
            jpeg,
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

fn current_layers(target: TargetBinding, bounds: [f64; 4], keep: &[[f64; 4]]) -> Result<Vec<CapturedWindow>, String> {
    let raw = probe::raw_windows();
    let windows = winlist::window_infos(&raw, &probe::memo_start_time());
    let mut layers = private_layers(&windows, target, bounds, keep)?;
    for (hwnd, rect, _) in &mut layers {
        let window = raw
            .iter()
            .find(|w| w.hwnd == *hwnd)
            .ok_or("capture: window disappeared")?;
        let [l, t, r, b] = window.window_rect;
        *rect = [l.into(), t.into(), (r - l).into(), (b - t).into()];
    }
    Ok(layers)
}
impl Capture for WinCapture {
    fn last_encode_us(&self) -> u64 {
        self.encode_us
    }
    fn validate_layout(&self) -> Result<(), String> {
        self.stop.check()?;
        let current = monitors();
        if current.len() != self.monitors.len() || !current.iter().zip(&self.monitors).all(|(a, b)| same_monitor(a, b))
        {
            return Err("display layout changed, restart sharing".into());
        }
        Ok(())
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        // Per-monitor DPI aware: points are physical pixels on Windows.
        let mut displays: Vec<_> = self
            .monitors
            .iter()
            .enumerate()
            .map(|(i, m)| DisplayInfo {
                id: i as u32 + 1,
                width_pt: (m.rect[2] - m.rect[0]) as f64,
                height_pt: (m.rect[3] - m.rect[1]) as f64,
                scale: 1.0,
                origin: [m.rect[0] as f64, m.rect[1] as f64],
            })
            .collect();
        if self.target.is_none()
            && let Some([x, y, width_pt, height_pt]) = combined_bounds(&self.monitors)
        {
            displays.push(DisplayInfo {
                id: crate::desktop::ALL_DISPLAYS,
                origin: [x, y],
                width_pt,
                height_pt,
                scale: 1.0,
            });
        }
        displays
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        if display == crate::desktop::ALL_DISPLAYS && self.target.is_none() {
            return combined_bounds(&self.monitors);
        }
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
        let result = self.grab_once(display, plan);
        // SAFETY: query our own device. A removed device invalidates every stream.
        if result.is_err() && unsafe { self.d3d.device.GetDeviceRemovedReason() }.is_err() {
            self.stop.check()?;
            self.streams.clear();
            self.d3d = D3d::new()?;
            return self.grab_once(display, plan);
        }
        result
    }
}
impl WinCapture {
    fn grab_once(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        self.validate_layout()?;
        let bounds = self.display_bounds(display).ok_or("capture: unknown display")?;
        let Some(keep) = &plan.keep else {
            if self.target.is_some() || plan.region != bounds {
                return Err("capture: invalid full-screen plan".into());
            }
            if display == crate::desktop::ALL_DISPLAYS {
                let mut canvas = Bgra::black(bounds[2] as u32, bounds[3] as u32);
                for id in 1..=self.monitors.len() as u32 {
                    self.stop.check()?;
                    let (image, rect) = self.monitor_stream(id)?;
                    frame::place_monitor(&mut canvas, [bounds[0] as i32, bounds[1] as i32], rect, &image)?;
                }
                let frame = self.encode(canvas, None)?;
                self.validate_layout()?;
                for stream in self.streams.values() {
                    stream.check()?;
                }
                return Ok(frame);
            }
            let (img, rect) = self.monitor_stream(display)?;
            if [img.width as f64, img.height as f64] != [bounds[2], bounds[3]] {
                return Err("capture: monitor size changed".into());
            }
            // A monitor stream already owns the exact full image. Never take this
            // shortcut for private windows, which still require masking.
            if [rect[0] as f64, rect[1] as f64] != [bounds[0], bounds[1]] {
                return Err("capture: monitor origin changed".into());
            }
            let frame = self.encode(img, None)?;
            self.validate_layout()?;
            self.streams[&-(display as isize)].check()?;
            return Ok(frame);
        };
        let target = self.target.ok_or("capture: Private mode without a bound target")?;
        let wanted = match current_layers(target, bounds, keep) {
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
        if current_layers(target, bounds, keep)? != wanted {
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
    fn desktop_bounds_handle_mixed_dpi_and_limit_sparse_allocations() {
        let first = Monitor {
            handle: HMONITOR::default(),
            rect: [0, 0, 1920, 1080],
            dpi: Some([96, 96]),
        };
        let second = Monitor {
            rect: [-2560, -360, 0, 1080],
            dpi: Some([144, 144]),
            ..first
        };
        assert_eq!(combined_bounds(&[first, second]), Some([-2560., -360., 4480., 1440.]));
        assert_eq!(combined_bounds(&[first]), None);
        assert_eq!(
            combined_bounds(&[
                first,
                Monitor {
                    rect: [50000, 0, 51000, 1080],
                    ..second
                }
            ]),
            None
        );
    }

    #[test]
    fn hardware_failure_falls_back_to_warp() {
        let mut attempts = vec![];
        create_device(|driver| {
            attempts.push(driver);
            if driver == D3D_DRIVER_TYPE_HARDWARE {
                Err("removed".into())
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(attempts, [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP]);
    }
    #[test]
    fn stale_frames_and_transient_dpi_failures() {
        assert!(!fresh(80, 85, Some(60)));
        assert!(!fresh(90, 85, Some(90)));
        assert!(fresh(91, 85, Some(90)));
        let a = Monitor {
            handle: HMONITOR::default(),
            rect: [-1920, 0, 0, 1080],
            dpi: Some([144, 144]),
        };
        assert!(same_monitor(&a, &Monitor { dpi: None, ..a }));
        assert!(!same_monitor(
            &a,
            &Monitor {
                dpi: Some([96, 96]),
                ..a
            }
        ));
    }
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
