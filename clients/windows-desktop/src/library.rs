//! Credential-free, one-operation helpers. The webview cannot supply a plan,
//! a path, an executable, a URL, or a history entry.
use crate::{brain::Brain, controller::Controller, settings::Provider};
use freefall_client_core::transport::{Incoming, Transport};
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
    },
    CheckPlan,
}

const FAILED: &str = "The local service did not respond. Reopen the library or check the installation.";

fn exchange(data: Value) -> Result<Value, String> {
    let (_brain, mut pipe) = Brain::spawn(Arc::default())?;
    request(&mut pipe, data)
}

pub(crate) fn request(pipe: &mut crate::brain::Pipe, request: Value) -> Result<Value, String> {
    pipe.send_text(json!({ "library": request }).to_string())?;
    let Some(Incoming::Text(text)) = pipe.recv(Duration::from_secs(25))? else {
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

pub async fn call(host: &Controller, request: Value) -> Result<Value, String> {
    {
        let mut state = host.lock();
        state.idle()?;
        state.library_busy = true;
    }
    let result = tauri::async_runtime::spawn_blocking(move || exchange(request)).await;
    host.lock().library_busy = false;
    result.map_err(|_| FAILED)?
}

#[tauri::command]
pub async fn library(host: crate::Host<'_>, request: Request) -> Result<Value, String> {
    let mut data = serde_json::to_value(&request).map_err(|_| FAILED)?;
    if let Request::SaveRoutine { run, .. } = &request {
        data["candidate"] = host.lock().candidate(*run)?;
    }
    call(&host, data).await
}

#[cfg(test)]
mod tests {
    use super::*;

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
