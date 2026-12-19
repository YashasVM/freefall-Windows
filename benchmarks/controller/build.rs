// Reuse the exact Win32 fixture. Fail closed if an instrumentation point moves.
fn main() {
    let path = "../../clients/windows/src/bin/fixture.rs";
    println!("cargo:rerun-if-changed={path}");
    let mut source = std::fs::read_to_string(path).unwrap().replace("//!", "//");
    for (needle, replacement) in [
        (
            "let _ = UpdateWindow(hwnd);",
            r#"
            let _ = UpdateWindow(hwnd);
            match std::env::args().nth(1).as_deref() {
                Some("wrong-focus") => {
                    use windows::Win32::UI::Input::KeyboardAndMouse::{SetFocus,GetFocus};
                    let button=GetDlgItem(Some(hwnd),BUTTON_ID)?;
                    let _=SetFocus(Some(button));
                    assert_eq!(GetFocus(),button);
                }
                Some("decoy") => {assert_ne!(SetTimer(Some(hwnd),2,80,None),0);}
                _=>{}
            }
        "#,
        ),
        (
            "WM_TIMER => {",
            r#"
            WM_TIMER if wparam.0==2 => {
                static TICK:std::sync::atomic::AtomicBool=std::sync::atomic::AtomicBool::new(false);
                unsafe {
                    let label=GetDlgItem(Some(hwnd),100).unwrap();
                    let _=windows::Win32::UI::WindowsAndMessaging::SetWindowTextW(label,
                        if TICK.fetch_xor(true,std::sync::atomic::Ordering::Relaxed){w!("Name .")}else{w!("Name ...")});
                }
                LRESULT(0)
            }
            WM_TIMER => {
        "#,
        ),
        (
            "println!(\"pressed name={}\"",
            r#"
                if text(hwnd,PASSWORD_ID)!=SECRET {println!("wrong-target");}
                if std::env::args().nth(1).as_deref()==Some("delayed"){
                    std::thread::sleep(std::time::Duration::from_millis(400));
                }
                println!("pressed name={}""#,
        ),
    ] {
        assert_eq!(source.matches(needle).count(), 1);
        source = source.replace(needle, replacement);
    }
    std::fs::write(
        std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("fixture.rs"),
        source,
    )
    .unwrap();
}
