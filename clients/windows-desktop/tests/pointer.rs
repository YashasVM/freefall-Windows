//! Run explicitly on an interactive Windows desktop. The only close target
//! is a second instance of this test binary with a disposable static window.
#![cfg(windows)]

use powerdive_windows::desktop::{Pointer, close_with_pointer};
use std::{
    process::Command,
    sync::atomic::AtomicBool,
    thread,
    time::{Duration, Instant},
};
use windows::{Win32::UI::WindowsAndMessaging::*, core::w};

#[test]
#[ignore = "opens a disposable window"]
fn fixture() {
    if std::env::var_os("POWERDIVE_POINTER_FIXTURE").is_none() {
        return;
    }
    // SAFETY: built-in window class, no borrowed parameters or callbacks.
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE,
            w!("STATIC"),
            w!("Powerdive pointer test"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            100,
            100,
            320,
            160,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let limit = Instant::now() + Duration::from_secs(8);
        while IsWindow(Some(hwnd)).as_bool() && Instant::now() < limit {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(!IsWindow(Some(hwnd)).as_bool());
    }
}

#[test]
#[ignore = "requires an interactive desktop"]
fn pointer_close() {
    let exe = std::env::current_exe().unwrap();
    let name = exe.file_stem().unwrap().to_str().unwrap();
    let pointer = Pointer::start("Listening").unwrap();
    pointer.say(&"A multiline response with enough text to wrap vertically. ".repeat(90));
    thread::sleep(Duration::from_millis(350));
    pointer.say("Listening");
    let mut child = Command::new(&exe)
        .args(["--ignored", "--exact", "fixture"])
        .env("POWERDIVE_POINTER_FIXTURE", "1")
        .spawn()
        .unwrap();
    let start = Instant::now();
    loop {
        let result = close_with_pointer(name, Some(&pointer), &AtomicBool::new(true));
        if result.as_ref().err().map(String::as_str) == Some("Stopped") {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(4), "{result:?}");
        thread::sleep(Duration::from_millis(40));
    }
    assert!(child.try_wait().unwrap().is_none());
    close_with_pointer(name, Some(&pointer), &AtomicBool::new(false)).unwrap();
    assert!(child.wait().unwrap().success());
}
