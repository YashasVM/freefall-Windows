//! Non-activating status surface anchored below the primary display camera.
use super::{
    Window, animations,
    paint::Graphics,
    panel::{self, Panel},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::POINT,
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint},
    UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
};

type Update = (String, bool);

#[derive(Clone)]
pub struct Pointer(mpsc::Sender<Update>, Arc<AtomicU8>);

impl Pointer {
    pub fn start(label: &str) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel();
        let (ready, init) = mpsc::sync_channel(1);
        let label = label.to_owned();
        let meter = Arc::new(AtomicU8::new(0));
        let level = meter.clone();
        thread::Builder::new()
            .name("powerdive-pointer".into())
            .spawn(move || {
                if let Err(e) = run(rx, label, &ready, &level, Panel::float) {
                    let _ = ready.try_send(Err(e));
                }
            })
            .map_err(|e| e.to_string())?;
        init.recv_timeout(Duration::from_secs(8))
            .map_err(|_| "Pointer unavailable")??;
        Ok(Self(tx, meter))
    }

    /// Only the latest amplitude matters. Never queue audio on the paint thread.
    pub fn level(&self, level: f64) {
        self.1.store((level * 255.) as u8, Ordering::Relaxed);
    }

    pub fn say(&self, text: &str) {
        let _ = self.0.send((text.to_owned(), false));
    }

    pub fn status(&self, text: &str) {
        let _ = self.0.send((text.to_owned(), true));
    }

    pub fn point(&self, label: &str, _target: [i32; 2]) {
        self.say(label);
    }
}

fn run(
    rx: mpsc::Receiver<Update>,
    mut label: String,
    ready: &mpsc::SyncSender<Result<(), String>>,
    level: &AtomicU8,
    mut present: impl FnMut(&mut Panel, &Window) -> Result<(), String>,
) -> Result<(), String> {
    // Keep monitor rectangles and the layered window in physical pixels
    // even if the host created this worker before initializing its DPI mode.
    use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
    // SAFETY: this dedicated renderer thread owns all its HWNDs.
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let _graphics = Graphics::start()?;
    let animate = animations();
    let mut surface: Option<Panel> = None;
    let mut first = true;
    let mut check_display = Instant::now();
    let mut next_frame = Instant::now();
    let epoch = Instant::now();
    let mut dirty = true;
    let mut pages = Vec::new();
    let mut page = 0;
    let mut page_start = Instant::now();
    let mut expires = None;
    let mut current = 46.;
    let mut amplitude = 0.;
    let mut measure = true;

    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let mut scale = 1.;
    #[cfg(test)]
    let started = Instant::now();
    while panel::pump() {
        #[cfg(test)]
        assert!(started.elapsed() < Duration::from_secs(10));
        let now = Instant::now();
        if now >= check_display {
            check_display = now + Duration::from_secs(1);
            let old = info.rcMonitor;
            let old_scale = scale;
            // SAFETY: the primary display contains the screen origin.
            unsafe {
                let h = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTONEAREST);
                if !GetMonitorInfoW(h, &mut info).as_bool() {
                    return Err("Display unavailable".into());
                }
                let (mut dx, mut dy) = (96, 96);
                let _ = GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
                scale = dx.max(96) as f64 / 96.;
            }
            if old != info.rcMonitor || old_scale != scale {
                measure = true;
                dirty = true;
            }
        }
        if animate && now >= next_frame {
            next_frame = now + Duration::from_millis(if label == "Listening" { 80 } else { 40 });
            dirty = true;
        }
        if expires.is_some_and(|at| Instant::now() >= at) {
            expires = None;
            label = "Listening".to_string();
            measure = true;
            dirty = true;
        }
        if pages.len() > 1 && page_start.elapsed() >= Duration::from_secs(14) {
            page = (page + 1) % pages.len();
            page_start = Instant::now();
            dirty = true;
        }
        if dirty {
            let r = info.rcMonitor;
            let width = (326. * scale).ceil();
            if measure {
                let clip = [0., 0., width, 64. * scale];
                let w = Window {
                    id: 0,
                    clip,
                    rect: clip,
                    scale,
                    scan: Default::default(),
                };
                if surface.is_none() {
                    surface = Some(Panel::new(&w)?);
                }
                let canvas = surface.as_mut().unwrap().canvas(&w)?;
                pages = canvas.bubble_pages(&label, scale, (340. * scale).min((r.bottom - r.top) as f64 * 0.65))?;
                page = 0;
                page_start = Instant::now();
                measure = false;
            }
            let goal = pages[page].1;
            current = if animate && (goal - current).abs() > 1. {
                current + (goal - current) * 0.32
            } else {
                goal
            };
            let height = (current + 16. * scale).ceil();
            let left = (r.left as f64 + (f64::from(r.right - r.left) - width) * 0.5).round();
            let top = r.top as f64 + (6. * scale).round();
            let clip = [left, top, width, height];
            let w = Window {
                id: 0,
                clip,
                rect: clip,
                scale,
                scan: Default::default(),
            };
            let panel = surface.as_mut().unwrap();
            {
                let canvas = panel.canvas(&w)?;
                let pulse = if animate {
                    let sample = f64::from(level.load(Ordering::Relaxed)) / 255.;
                    amplitude += (sample - amplitude) * if sample > amplitude { 0.75 } else { 0.32 };
                    let speed = if label == "Listening" { 3. } else { 8. };
                    0.35 * (epoch.elapsed().as_secs_f64() * speed).sin() + 2. * amplitude
                } else {
                    0.
                };
                canvas.buddy(
                    [left + 8. * scale, top + 8. * scale],
                    scale,
                    pulse,
                    &pages[page].0,
                    current,
                    (pages.len() > 1).then_some((page + 1) as f64 / pages.len() as f64),
                )?;
                canvas.finish()?;
            }
            present(panel, &w)?;
            if first {
                let _ = ready.send(Ok(()));
            }
            first = false;
            dirty = current != goal;
        }
        match rx.recv_timeout(Duration::from_millis(16)) {
            Ok((text, brief)) => {
                expires = brief.then(|| Instant::now() + Duration::from_millis(1300));
                if text == label {
                    continue;
                }
                measure = true;
                label = text;

                dirty = true;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(_) => {}
        }
    }
    Ok(())
}

#[test]
fn resize_hidden_overlay() {
    let (tx, rx) = mpsc::channel();
    let (ready, init) = mpsc::sync_channel(1);
    let mut heights = vec![];
    let mut width = None;
    let mut sent = false;
    let mut tx = Some(tx);
    run(rx, "Listening".into(), &ready, &AtomicU8::new(0), |panel, window| {
        panel.upload(window)?;
        let [left, top, w, h] = window.clip;
        // SAFETY: read only the primary display width.
        let screen = unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
                windows::Win32::UI::WindowsAndMessaging::SM_CXSCREEN,
            )
        };
        assert!((left + w / 2. - screen as f64 / 2.).abs() <= 1.);
        assert_eq!(top, (6. * window.scale).round());
        assert_eq!(*width.get_or_insert(w), w);
        heights.push(h);
        if heights.len() == 1 {
            tx.as_ref()
                .unwrap()
                .send(("A long response to wrap vertically. ".repeat(120), false))
                .unwrap();
        } else if !sent && h >= 300. * window.scale {
            sent = true;
            tx.as_ref().unwrap().send(("Listening".to_owned(), false)).unwrap();
        } else if sent && h <= 63. * window.scale {
            tx.take();
        }
        assert!(heights.len() < 100);
        Ok(())
    })
    .unwrap();
    init.try_recv().unwrap().unwrap();
    assert!(sent);
}
