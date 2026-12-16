#![windows_subsystem = "windows"]

mod brain;
mod controller;
mod credentials;
mod library;
mod settings;
mod speech;
mod voice;

use controller::{Choice, Consent, Controller, State, View};
use freefall_windows::desktop::{self, Mode};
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
    settings: Settings,
    view: View,
    warning: Option<String>,
}

#[tauri::command]
fn initialize(host: Host<'_>) -> Initial {
    let state = host.lock();
    Initial {
        settings: state.settings.clone(),
        view: state.snapshot(),
        warning: state.startup_warning.clone(),
    }
}

#[tauri::command]
fn app_choices(host: Host<'_>) -> Result<Vec<Choice>, String> {
    let apps = desktop::apps();
    host.lock().choices(apps)
}

#[tauri::command]
fn open_local(host: Host<'_>, name: String) -> Result<(), String> {
    // Only the pre-capture picker calls this. The engine accepts fixed aliases.
    let mut state = host.lock();
    state.idle()?;
    desktop::open_local(&name)?;
    state.choices(Vec::new())?;
    Ok(())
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
    if settings.provider == Provider::Chatgpt && host.lock().settings.provider != Provider::Chatgpt {
        library::call(&host, json!({"action": "checkPlan"})).await?;
    }
    let mut state = host.lock();
    state.idle()?;
    if !key.is_empty() {
        credentials::write(settings.provider, &mut key)?;
    } else if settings.provider.uses_api_key() && credentials::read(settings.provider)?.is_none() {
        return Err("Enter an API key to use this provider.".into());
    }
    settings.save(&state.dir)?;
    state.settings = settings;
    state.startup_warning = None;
    Ok(())
}

#[tauri::command]
async fn prepare(host: Host<'_>, target: String, mode: Mode, text: String) -> Result<Consent, String> {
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
    if let Some(tray) = app.tray_by_id("freefall") {
        let status = if view.sharing && view.review.as_ref().is_some_and(|r| r.mode == Mode::Drive) {
            "Drive · sharing and controlling one app"
        } else if view.sharing {
            "Sharing one app"
        } else if view.active {
            "Task running"
        } else {
            "Sharing off"
        };
        let _ = tray.set_tooltip(Some(format!("Freefall · {status}")));
    }
    let _ = app.emit_to("main", "session", view);
}

#[tauri::command]
fn start(app: AppHandle, host: Host<'_>, review: u32, drive: bool) -> Result<View, String> {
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
    host.start(
        review,
        drive,
        Arc::new(move |view| {
            if drive && let Ok(mut transition) = focus.lock() {
                transition(&view, &app);
            }
            publish(&app, view)
        }),
    )
}

#[tauri::command]
fn confirm(app: AppHandle, host: Host<'_>, run: u32, id: String, approved: bool) -> Result<View, String> {
    let mut state = host.lock();
    state.confirm(run, id, approved)?;
    let view = state.snapshot();
    drop(state);
    if approved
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
            open_local,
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
            voice::speech,
            voice::preferences,
            voice::save_preferences,
            speech::silence,
            voice::end_speech,
            clear
        ])
        .setup(|app| {
            let state = State::new(app.path().app_local_data_dir()?);
            app.manage(Controller(Arc::new(Mutex::new(state))));
            voice::setup(app.handle());
            let open = MenuItem::with_id(app, "open", "Open Freefall", true, None::<&str>)?;
            let stop = MenuItem::with_id(app, "stop", "Stop task and sharing", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit Freefall", true, None::<&str>)?;
            let separator = PredefinedMenuItem::separator(app)?;
            let menu = Menu::with_items(app, &[&open, &stop, &separator, &quit])?;
            TrayIconBuilder::with_id("freefall")
                .icon(app.default_window_icon().ok_or("Missing Freefall icon")?.clone())
                .tooltip("Freefall · Sharing off")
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
                control.blur();
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                stop_current(window.app_handle());
                let _ = window.hide();
            }
        })
        .run(tauri::generate_context!())
        .expect("Freefall could not start. Check the Microsoft Edge WebView2 runtime.");
}
