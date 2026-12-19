#![windows_subsystem = "windows"]

mod brain;
mod controller;
mod controls;
mod credentials;
mod diagnostics;
mod library;
mod settings;
mod speech;
mod training;
mod voice;

use controller::{Choice, Consent, Controller, State, View};
use powerdive_windows::desktop::{self, Mode};
use serde::Serialize;
use serde_json::json;
use settings::{Provider, Settings};
use std::sync::{Arc, Mutex};
use tauri::{
    AppHandle, Emitter, Manager, WindowEvent,
    menu::{Menu, MenuItem, PredefinedMenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};

type Host<'a> = tauri::State<'a, Controller>;

#[derive(Serialize)]
struct Initial {
    displays: Vec<(u32, String)>,
    profiles: Vec<String>,
    settings: Settings,
    view: View,
    warning: Option<String>,
}

#[tauri::command]
fn initialize(host: Host<'_>) -> Initial {
    let state = host.lock();
    Initial {
        displays: (1..=powerdive_windows::win::capture::display_layout().len() as u32)
            .chain([desktop::ALL_DISPLAYS])
            .filter_map(|id| controller::desktop_label(id).ok().map(|label| (id, label)))
            .collect(),
        profiles: settings::profiles(),
        settings: state.settings.clone(),
        view: state.snapshot(),
        warning: state.startup_warning.clone(),
    }
}

#[tauri::command]
fn expand_panel(window: tauri::WebviewWindow, expanded: bool) {
    // Preserve a manually resized panel when switching between tasks and dialogs.
    static RESTORE: Mutex<Option<tauri::PhysicalSize<u32>>> = Mutex::new(None);
    let Ok(mut saved) = RESTORE.lock() else { return };
    if !expanded {
        if let Some(size) = saved.take() {
            let _ = window.set_size(size);
        }
        return;
    }
    if saved.is_some() {
        return;
    }
    if let (Ok(size), Ok(Some(display)), Ok(pos)) =
        (window.inner_size(), window.current_monitor(), window.outer_position())
    {
        let limit = display.work_area().position.y + display.work_area().size.height as i32 - pos.y;
        let height = ((650. * display.scale_factor()) as u32).min((limit - 72).max(0) as u32);
        if height > size.height && window.set_size(tauri::PhysicalSize::new(size.width, height)).is_ok() {
            *saved = Some(size);
        }
    }
}

#[tauri::command]
fn app_choices(host: Host<'_>) -> Result<Vec<Choice>, String> {
    let apps = desktop::apps();
    host.lock().choices(apps)
}

#[tauri::command]
fn open_local(host: Host<'_>, name: String) -> Result<(), String> {
    // Only direct local requests can use this. The engine accepts fixed aliases.
    let mut state = host.lock();
    state.idle()?;
    desktop::open_local(&name)?;
    state.choices(Vec::new())?;
    Ok(())
}

#[tauri::command]
async fn close_local(app: AppHandle, name: String) -> Result<(), String> {
    let host = app.state::<Controller>();
    let guard = library::Busy::acquire(&host)?;
    let result = tauri::async_runtime::spawn_blocking(move || {
        let _guard = guard;
        desktop::close_local(&name)
    })
    .await;
    host.lock().choices(Vec::new())?;
    result.map_err(|_| "Close request interrupted.")?
}

#[tauri::command]
async fn desktop_control(app: AppHandle, text: String) -> Result<String, String> {
    let raw = text;
    let text = voice::live::normalize_request(&raw);
    let command = controls::parse_original(&raw, &text).ok_or("Try a single window, navigation or link command.")?;
    let foreground = !matches!(command, controls::Control::Settings(_))
        && !matches!(command, controls::Control::Window(_,name) if !name.is_empty());
    let describe = matches!(command, controls::Control::Describe { .. });
    let window = app.get_webview_window("main").ok_or("Powerdive window unavailable.")?;
    let host = app.state::<Controller>();
    let guard = library::Busy::acquire(&host)?;
    // Typed commands and push-to-talk can arrive while Powerdive owns focus.
    // Let Windows reactivate the preceding app before querying its controls.
    // WebView2 can own keyboard focus inside the Tauri top-level window.
    let hide = foreground
        && window.hwnd().is_ok_and(|hwnd| {
            // SAFETY: read-only comparison of borrowed top-level handles.
            unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow().0 == hwnd.0 }
        });
    let result = async {
        if hide {
            window.hide().map_err(|e| e.to_string())?;
        }
        tauri::async_runtime::spawn_blocking(move || {
            let _guard = guard;
            if hide {
                use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
                let mut ready = false;
                for _ in 0..30 {
                    let mut pid = 0;
                    // SAFETY: borrow the foreground handle and a local output variable.
                    unsafe {
                        GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid));
                    }
                    if pid != 0 && pid != std::process::id() {
                        ready = true;
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
                if !ready {
                    return Err("Bring the target window forward first.".into());
                }
            }
            let cmd = controls::parse_original(&raw, &text).ok_or("Unknown command.")?;
            let pointer = if matches!(cmd, controls::Control::Window(..) | controls::Control::Click(..)) {
                desktop::Pointer::start("Working…").ok()
            } else {
                None
            };
            cmd.run(pointer.as_ref(), &std::sync::atomic::AtomicBool::new(false))
        })
        .await
        .map_err(|_| "Desktop control interrupted.".to_owned())?
    }
    .await;
    if hide && (describe || result.is_err()) {
        show(&app);
    }
    result
}

#[tauri::command]
fn key_present(provider: Provider) -> Result<bool, String> {
    Ok(credentials::read(provider)?.is_some())
}

#[tauri::command]
fn remove_key(host: Host<'_>, provider: Provider) -> Result<(), String> {
    let mut state = host.lock();
    state.idle()?;
    credentials::remove(provider)
}

#[tauri::command]
async fn save_settings(host: Host<'_>, settings: Settings, key: String) -> Result<(), String> {
    let mut key = credentials::Secret::new(key);
    settings.validate()?;
    if settings.provider == Provider::Chatgpt {
        library::call(&host, json!({"action": "checkPlan", "profile": settings.profile})).await?;
    }
    let mut state = host.lock();
    state.idle()?;
    if !key.is_empty() {
        credentials::write(settings.provider, &mut key)?;
    } else if settings.provider.uses_api_key() && credentials::read(settings.provider)?.is_none() {
        return Err("Enter an API key to use this provider.".into());
    }
    settings.save(&state.dir)?;
    powerdive_windows::win::input::set_pace(settings.pace);
    state.settings = settings;
    state.startup_warning = None;
    Ok(())
}

#[tauri::command]
async fn prepare(
    host: Host<'_>,
    target: String,
    mode: Mode,
    text: String,
    allowed: Option<Vec<String>>,
) -> Result<Consent, String> {
    if let Some(ids) = allowed {
        if mode != Mode::Drive {
            return Err("App restrictions require desktop Drive.".into());
        }
        return host.lock().restricted_task(&target, text, ids);
    }
    // A dictated name may end in a period. The brain's own matcher resolves
    // it, then the same immutable review as the explicit Library button runs.
    if target != "demo"
        && text.len() <= 4000
        && text
            .split_whitespace()
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case("run"))
    {
        let value = library::call(&host, json!({"action":"findRoutine", "text":text})).await?;
        if !value.is_null() {
            return review_saved(&host, &target, mode, value);
        }
    }
    host.lock().prepare(&target, mode, text)
}

#[tauri::command]
async fn prepare_routine(host: Host<'_>, target: String, mode: Mode, name: String) -> Result<Consent, String> {
    let value = library::call(&host, json!({"action": "getRoutine", "name": name})).await?;
    review_saved(&host, &target, mode, value)
}

fn review_saved(host: &Controller, target: &str, mode: Mode, value: serde_json::Value) -> Result<Consent, String> {
    let routine: library::Routine = serde_json::from_value(value).map_err(|_| "Invalid saved routine.")?;
    host.lock()
        .review(target, mode, format!("Run {}", routine.name), Some(routine))
}

#[tauri::command]
fn discard_review(host: Host<'_>, review: u32) {
    host.lock().discard_review(review);
}

fn publish(app: &AppHandle, view: View) {
    if let Some(tray) = app.tray_by_id("powerdive") {
        let status = if view.sharing
            && view
                .review
                .as_ref()
                .is_some_and(|r| controller::desktop_scope(&r.scope))
        {
            "Controlling selected desktop"
        } else if view.sharing && view.review.as_ref().is_some_and(|r| r.mode == Mode::Drive) {
            "Drive · sharing and controlling one app"
        } else if view.sharing {
            "Sharing one app"
        } else if view.active {
            "Task running"
        } else if view.listening {
            "Listening · desktop voice"
        } else {
            "Sharing off"
        };
        let _ = tray.set_tooltip(Some(format!("Powerdive · {status}")));
    }
    if !view.active && (view.error.is_some() || view.failed > 0 || view.review.is_some()) {
        static LAST_LOGGED: Mutex<(Option<u32>, u32)> = Mutex::new((None, 0));
        let key = (view.review.as_ref().map(|r| r.id), view.revision);
        let mut last = LAST_LOGGED.lock().unwrap_or_else(|e| e.into_inner());
        if *last != key {
            *last = key;
            let failed = view.error.is_some() || view.failed > 0;
            diagnostics::record(
                if failed { "task.failed" } else { "task.finished" },
                if failed { "error" } else { "info" },
                json!({
                    "runId": view.review.as_ref().map(|r| r.id),
                    "mode": view.review.as_ref().map(|r| r.mode),
                    "performance": view.performance,
                    "completed": view.status == "Completed",
                    "actions": view.actions,
                    "failed": view.failed,
                    "hasError": view.error.is_some(),
                    "hasWarning": view.warning.is_some(),
                }),
            );
        }
    }
    let _ = app.emit_to("main", "session", view);
}

#[tauri::command]
fn start(app: AppHandle, host: Host<'_>, review: u32, drive: bool) -> Result<View, String> {
    let typed = host.lock().pending_desktop(review);
    let mut previous = (false, None);
    let focus = Mutex::new(move |view: &View, app: &AppHandle| {
        let current = (view.sharing, view.confirmation.as_ref().map(|c| c.id.clone()));
        if current.1.is_some() && current.1 != previous.1 {
            show(app);
        } else if current.0
            && !previous.0
            && let Some(window) = app.get_webview_window("main")
        {
            let _ = window.minimize();
        }
        previous = current;
    });
    let hud = if typed {
        desktop::Pointer::start("Working…").ok()
    } else {
        None
    };
    let restore = app.clone();
    if drive || typed {
        hide_for_capture(&app)?;
    }
    let result = host.start(
        review,
        drive,
        Arc::new(move |view| {
            if let Some(p) = &hud {
                p.say(view.replies.last().map(String::as_str).unwrap_or(&view.status));
            }
            if (typed || drive) && !view.active {
                show(&app);
            }
            if drive && let Ok(mut transition) = focus.lock() {
                transition(&view, &app);
            }
            publish(&app, view)
        }),
    );
    if result.is_err() && (drive || typed) {
        show(&restore);
    }
    result
}

fn hide_for_capture(app: &AppHandle) -> Result<(), String> {
    let window = app.get_webview_window("main").ok_or("Powerdive window unavailable.")?;
    window.hide().map_err(|_| "Cannot hide Powerdive before sharing.")?;
    if window.is_visible().unwrap_or(true) {
        return Err("Wait for Powerdive to hide before sharing.".into());
    }
    Ok(())
}

#[tauri::command]
fn confirm(app: AppHandle, host: Host<'_>, run: u32, id: String, approved: bool) -> Result<View, String> {
    let view = {
        let mut state = host.lock();
        state.confirm(run, id, approved)?;
        state.snapshot()
    };
    let desktop = view.listening;
    if approved
        && desktop
        && let Some(window) = app.get_webview_window("main")
    {
        window.hide().map_err(|_| "Cannot return to the desktop.")?;
    }
    if approved
        && !desktop
        && view.review.as_ref().is_some_and(|r| r.mode == Mode::Drive)
        && let Some(window) = app.get_webview_window("main")
    {
        let _ = window.minimize();
    }
    Ok(view)
}

#[tauri::command]
fn drawings(host: Host<'_>, run: u32, paused: Option<bool>) -> Result<View, String> {
    host.lock().drawings(run, paused)
}

#[tauri::command]
fn stop(app: AppHandle) {
    stop_current(&app);
}

fn stop_current(app: &AppHandle) {
    let host = app.state::<Controller>();
    let view = {
        let mut state = host.lock();
        if let Some(listening) = &state.listening {
            listening.store(true, std::sync::atomic::Ordering::Release);
        }
        state.stop();
        state.snapshot()
    };
    publish(app, view);
}

#[tauri::command]
fn clear(host: Host<'_>) -> Result<View, String> {
    host.lock().clear()
}

fn show(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _, _| show(app)))
        .invoke_handler(tauri::generate_handler![
            initialize,
            library::library,
            app_choices,
            expand_panel,
            open_local,
            close_local,
            desktop_control,
            key_present,
            remove_key,
            save_settings,
            prepare,
            prepare_routine,
            discard_review,
            start,
            confirm,
            drawings,
            stop,
            voice::live::listen_desktop,
            voice::speech,
            voice::preferences,
            voice::save_preferences,
            speech::silence,
            voice::end_speech,
            diagnostics::diagnostics_summary,
            diagnostics::diagnostics_open_folder,
            diagnostics::diagnostics_export_report,
            diagnostics::diagnostics_clear,
            training::training_history,
            training::training_enable,
            training::training_clear,
            clear
        ])
        .setup(|app| {
            if let Some(window) = app.get_webview_window("main")
                && let Ok(Some(display)) = window.primary_monitor()
                && let Ok(size) = window.outer_size()
            {
                let top = display.position();
                let x = top.x + (display.size().width as i32 - size.width as i32) / 2;
                let _ = window.set_position(tauri::PhysicalPosition::new(
                    x,
                    top.y + (12. * display.scale_factor()) as i32,
                ));
            }
            let data_dir = app.path().app_local_data_dir()?;
            diagnostics::init(data_dir.clone());
            app.manage(training::Recorder::new(data_dir.clone()));
            let state = State::new(data_dir);
            powerdive_windows::win::input::set_pace(state.settings.pace);
            app.manage(Controller(Arc::new(Mutex::new(state))));
            let _ = library::warm_apps();
            voice::setup(app.handle());
            voice::launcher_shortcut(app.handle().clone());
            let open = MenuItem::with_id(app, "open", "Open Powerdive", true, None::<&str>)?;
            let handsfree = MenuItem::with_id(app, "handsfree", "Hands-free desktop…", true, None::<&str>)?;
            let stop = MenuItem::with_id(app, "stop", "Stop listening and sharing", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit Powerdive", true, None::<&str>)?;
            let separator = PredefinedMenuItem::separator(app)?;
            let menu = Menu::with_items(app, &[&open, &handsfree, &stop, &separator, &quit])?;
            TrayIconBuilder::with_id("powerdive")
                .icon(app.default_window_icon().ok_or("Missing Powerdive icon")?.clone())
                .tooltip("Powerdive · Sharing off")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show(tray.app_handle());
                    }
                })
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => show(app),
                    "handsfree" => {
                        show(app);
                        let _ = app.emit_to("main", "handsfree-request", ());
                    }
                    "stop" => stop_current(app),
                    "quit" => {
                        stop_current(app);
                        app.exit(0);
                    }
                    _ => {}
                })
                .build(app)?;
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::Focused(false) = event
                && let Some(host) = window.try_state::<Controller>()
                && let Some(control) = &host.lock().voice
            {
                let control = control.clone();
                let window = window.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(600));
                    if !window.is_focused().unwrap_or(false) {
                        control.blur();
                    }
                });
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                stop_current(window.app_handle());
                let _ = window.hide();
            }
        })
        .run(tauri::generate_context!())
        .expect("Powerdive could not start. Check the Microsoft Edge WebView2 runtime.");
}
