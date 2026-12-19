//! Credential-free, one-operation helpers. The webview cannot supply a plan,
//! a path, an executable, a URL, or a history entry.
use crate::{brain::Brain, controller::Controller, settings::Provider};
use powerdive_client_core::transport::{Incoming, Transport};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

#[derive(Clone, Deserialize, Serialize)]
pub struct Routine {
    pub name: String,
    pub plan: Value,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
pub enum Request {
    History,
    DeleteHistory {
        id: u64,
    },
    ClearHistory,
    Notes,
    AddNote {
        app: String,
        line: String,
    },
    RemoveNotes {
        app: String,
    },
    ClearNotes,
    Memory,
    SaveMemory {
        text: String,
    },
    Routines,
    SaveRoutine {
        name: String,
        run: u32,
    },
    EditRoutine {
        name: String,
        new_name: String,
        goal: String,
    },
    DeleteRoutine {
        name: String,
    },
    ClearRoutines,
    Models {
        provider: Provider,
        #[serde(default)]
        profile: String,
    },
    CheckPlan {
        #[serde(default)]
        profile: String,
    },
    PlanStatus {
        #[serde(default)]
        profile: String,
    },
    Login {
        #[serde(default)]
        profile: String,
    },
    OpenInstalled {
        name: String,
    },
}

const FAILED: &str = "The local service did not respond. Reopen the library or check the installation.";

// A single STA owns the Windows catalog. Never replay a launch after a lost response.
static APPS: std::sync::Mutex<Option<(Brain, crate::brain::Pipe)>> = std::sync::Mutex::new(None);

pub(crate) fn warm_apps() -> Result<(), String> {
    let mut cache = APPS.lock().map_err(|_| FAILED)?;
    if cache.is_none() {
        let (brain, mut pipe) = Brain::spawn(Arc::default())?;
        pipe.send_text(json!({"apps":true}).to_string())?;
        *cache = Some((brain, pipe));
    }
    Ok(())
}

pub(crate) fn exchange(data: Value) -> Result<Value, String> {
    if data["action"] == "openInstalled" {
        warm_apps()?;
        let mut cache = APPS.lock().map_err(|_| FAILED)?;
        let result = request(&mut cache.as_mut().ok_or(FAILED)?.1, data);
        if result.is_err() {
            cache.take();
        }
        return result;
    }
    let (_brain, mut pipe) = Brain::for_profile(Arc::default(), data["profile"].as_str().unwrap_or_default())?;
    request(&mut pipe, data)
}

pub(crate) fn request(pipe: &mut crate::brain::Pipe, request: Value) -> Result<Value, String> {
    let timeout = if request["action"] == "login" {
        170
    } else if request["action"] == "openInstalled" {
        5
    } else {
        25
    };
    pipe.send_text(json!({ "library": request }).to_string())?;
    let Some(Incoming::Text(text)) = pipe.recv(Duration::from_secs(timeout))? else {
        return Err(FAILED.into());
    };
    let mut reply: Value = serde_json::from_str(&text).map_err(|_| FAILED)?;
    if let Some(error) = reply["error"].as_str() {
        return Err(error.to_owned());
    }
    reply.get_mut("ok").map(Value::take).ok_or_else(|| FAILED.to_owned())
}

pub fn record(record: Value) -> Result<(), String> {
    exchange(json!({"action": "record", "record": record})).map(|_| ())
}

pub(crate) struct Busy(Controller);

impl Busy {
    pub fn acquire(host: &Controller) -> Result<Self, String> {
        let mut state = host.lock();
        state.idle()?;
        state.library_busy = true;
        Ok(Self(host.clone()))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.lock().library_busy = false;
    }
}

pub async fn call(host: &Controller, request: Value) -> Result<Value, String> {
    let guard = Busy::acquire(host)?;
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = guard;
        exchange(request)
    })
    .await
    .map_err(|_| FAILED)?
}

#[tauri::command]
pub async fn library(host: crate::Host<'_>, request: Request) -> Result<Value, String> {
    let mut data = serde_json::to_value(&request).map_err(|_| FAILED)?;
    if let Request::SaveRoutine { run, .. } = &request {
        data["candidate"] = host.lock().candidate(*run)?;
    }
    if matches!(request, Request::OpenInstalled { .. }) {
        let guard = Busy::acquire(&host)?;
        return tauri::async_runtime::spawn_blocking(move || {
            let _guard = guard;
            let running: Vec<_> = powerdive_windows::desktop::apps()
                .into_iter()
                .map(|app| app.name)
                .collect();
            data["running"] = json!(running);
            let reply = exchange(data)?;
            if let Some(app) = reply["focus"].as_str() {
                powerdive_windows::desktop::window_action("focus", app, None, &Default::default())?;
            } else if reply["native"] == "OBS Studio" {
                powerdive_windows::desktop::open_local("OBS Studio")?;
            } else if reply != true {
                return Err("No unique app matched. Use its full name from Start.".into());
            }
            Ok(Value::Bool(true))
        })
        .await
        .map_err(|_| FAILED)?;
    }
    call(&host, data).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_busy_guard_releases_controller() {
        let host = Controller(Arc::default());
        let guard = Busy::acquire(&host).unwrap();
        assert!(Busy::acquire(&host).is_err());
        drop(guard);
        assert!(host.lock().idle().is_ok());
    }

    #[test]
    fn edit_request_carries_only_the_existing_name_and_replacement_text() {
        let data = json!({"action":"editRoutine","name":"Old","new_name":"Weekly","goal":"Search"});
        let request = serde_json::from_value::<Request>(data.clone()).unwrap();
        assert_eq!(serde_json::to_value(request).unwrap(), data);
    }

    #[test]
    fn library_operations_cannot_supply_plans_or_provider_urls() {
        for value in [
            json!({"action":"saveRoutine", "name":"test", "run":1, "candidate":{}}),
            json!({"action":"record", "record":{}}),
            json!({"action":"models", "provider":"ollama", "url":"http://example.com"}),
            json!({"action":"getRoutine", "name":"x"}),
        ] {
            assert!(serde_json::from_value::<Request>(value).is_err());
        }
    }
}
