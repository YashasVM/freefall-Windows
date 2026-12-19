//! Local, fixed Settings destinations shared by typed and spoken commands.
use crate::win::{self, ax::WinAx, probe};
use powerdive_client_core::{
    backend::Accessibility,
    privacy::{AxNode, TargetBinding},
};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use windows::{
    Win32::UI::{
        Shell::ShellExecuteW,
        WindowsAndMessaging::{GetForegroundWindow, GetWindowRect, SW_SHOWNORMAL},
    },
    core::{PCWSTR, w},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Page {
    Home,
    Display,
    Scale,
    Sound,
    Bluetooth,
    Wifi,
    Notifications,
    Apps,
    Mouse,
    Storage,
    Update,
}

impl Page {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim_end_matches(" please");
        if matches!(
            text,
            "what is my display scale"
                | "what's my display scale"
                | "show my display scale"
                | "open display settings and report the current scale"
                | "open display settings and read the current scale"
        ) {
            return Some(Self::Scale);
        }
        let (verb, name) = text.split_once(' ')?;
        if !matches!(verb, "open" | "show" | "launch" | "start") {
            return None;
        }
        Some(match name.trim_start_matches("the ").trim_start_matches("windows ") {
            "settings" => Self::Home,
            "display settings" => Self::Display,
            "sound settings" | "audio settings" => Self::Sound,
            "bluetooth settings" => Self::Bluetooth,
            "wifi settings" | "wi-fi settings" => Self::Wifi,
            "notification settings" | "notifications settings" => Self::Notifications,
            "installed apps" | "apps settings" => Self::Apps,
            "mouse settings" => Self::Mouse,
            "storage settings" => Self::Storage,
            "update" | "update settings" => Self::Update,
            _ => return None,
        })
    }

    fn destination(self) -> (PCWSTR, &'static str) {
        match self {
            Self::Home => (w!("ms-settings:"), "Settings"),
            Self::Display | Self::Scale => (w!("ms-settings:display"), "Display"),
            Self::Sound => (w!("ms-settings:sound"), "Sound"),
            Self::Bluetooth => (w!("ms-settings:bluetooth"), "Bluetooth & devices"),
            Self::Wifi => (w!("ms-settings:network-wifi"), "Wi-Fi"),
            Self::Notifications => (w!("ms-settings:notifications"), "Notifications"),
            Self::Apps => (w!("ms-settings:appsfeatures"), "Installed apps"),
            Self::Mouse => (w!("ms-settings:mousetouchpad"), "Mouse"),
            Self::Storage => (w!("ms-settings:storagesense"), "Storage"),
            Self::Update => (w!("ms-settings:windowsupdate"), "Windows Update"),
        }
    }

    pub fn open(self, stop: &AtomicBool) -> Result<String, String> {
        let _com = win::init()?;
        let (uri, heading) = self.destination();
        if stop.load(Ordering::Acquire) {
            return Err("Stopped".into());
        }
        // SAFETY: only static reviewed URI literals, no user-controlled parameters.
        let result = unsafe { ShellExecuteW(None, w!("open"), uri, None, None, SW_SHOWNORMAL) };
        if result.0 as isize <= 32 {
            return Err("Windows could not open Settings.".into());
        }
        let mut ax = WinAx::new()?;
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline && !stop.load(Ordering::Acquire) {
            if let Some(answer) = self.observe(&mut ax, heading) {
                if stop.load(Ordering::Acquire) {
                    break;
                }
                return Ok(answer);
            }
            std::thread::sleep(Duration::from_millis(45));
        }
        if stop.load(Ordering::Acquire) {
            return Err("Stopped".into());
        }
        Err(format!(
            "Settings launch requested. Could not verify {heading} on this PC."
        ))
    }

    fn observe(self, ax: &mut WinAx, heading: &str) -> Option<String> {
        // SAFETY: borrowed HWND and a local rectangle, no native input.
        let front = unsafe { GetForegroundWindow() };
        let (pid, _) = probe::owner_of(front);
        let path = probe::image_path(pid)?;
        if !path
            .to_ascii_lowercase()
            .ends_with(r"\immersivecontrolpanel\systemsettings.exe")
        {
            return None;
        }
        let target = TargetBinding {
            pid,
            start_time: probe::start_time(pid)?,
        };
        let mut r = Default::default();
        unsafe { GetWindowRect(front, &mut r) }.ok()?;
        let (width, height) = (r.right - r.left, r.bottom - r.top);
        if width <= 0 || height <= 0 {
            return None;
        }
        let nodes = ax
            .tree(
                target,
                [r.left.into(), r.top.into(), width.into(), height.into()],
                [width as u32, height as u32],
            )
            .ok()?;
        if unsafe { GetForegroundWindow() } != front
            || probe::owner_of(front).0 != pid
            || probe::start_time(pid) != Some(target.start_time)
        {
            return None;
        }
        let mut stack: Vec<_> = nodes.iter().collect();
        let mut page = self == Self::Home;
        let mut scales = Vec::new();
        while let Some(node) = stack.pop() {
            if node.secure || node.owner != Some(target) {
                continue;
            }
            stack.extend(&node.children);
            if node.rect[2] <= 0 || node.rect[3] <= 0 {
                continue;
            }
            if matches!(node.role.as_str(), "text" | "group") && node.title.as_deref() == Some(heading) {
                page = true;
            }
            if self == Self::Scale
                && let Some(n) = scale_value(node)
            {
                scales.push(n);
            }
        }
        if !page {
            return None;
        }
        if self == Self::Scale {
            scales.sort_unstable();
            scales.dedup();
            return match scales.as_slice() {
                [n] => Some(format!("Selected display scale is {n}%.")),
                _ => None,
            };
        }
        Some(format!("Opened {heading}"))
    }
}

fn scale_value(node: &AxNode) -> Option<u16> {
    if node.role != "combobox" || node.secure {
        return None;
    }
    let name = node.title.as_deref().unwrap_or("").to_ascii_lowercase();
    let id = node.id.as_deref().unwrap_or("").to_ascii_lowercase();
    if !name.starts_with("scale") && !id.contains("scal") && !id.contains("dpi") {
        return None;
    }
    let value = node.value.as_deref().filter(|v| v.contains('%')).unwrap_or(&name);
    let (before, _) = value.split_once('%')?;
    let n = before
        .split(|c: char| !c.is_ascii_digit())
        .rfind(|v| !v.is_empty())?
        .parse()
        .ok()?;
    (100..=500).contains(&n).then_some(n)
}

#[test]
fn only_whole_settings_commands_and_scale_values() {
    assert_eq!(Page::parse("open display settings"), Some(Page::Display));
    assert_eq!(
        Page::parse("open display settings and report the current scale"),
        Some(Page::Scale)
    );
    for s in [
        "open ms-settings:display",
        "open display settings and apply",
        "open update.exe",
        "open display settings; run",
    ] {
        assert_eq!(Page::parse(s), None);
    }
    let mut n = AxNode {
        role: "combobox".into(),
        title: Some("Scale 150% (Recommended)".into()),
        ..Default::default()
    };
    assert_eq!(scale_value(&n), Some(150));
    n.secure = true;
    assert_eq!(scale_value(&n), None);
}
