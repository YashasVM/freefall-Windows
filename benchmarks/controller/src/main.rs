#![allow(dead_code)]
#[path = "../../../clients/windows-desktop/src/controller.rs"]
mod controller;
#[path = "../../../clients/windows-desktop/src/settings.rs"]
mod settings;
mod library {
    #[derive(Clone, serde::Serialize)]
    pub struct Routine {
        pub name: String,
        pub plan: serde_json::Value,
    }
    pub fn record(_: serde_json::Value) -> Result<(), String> {
        panic!("history disabled")
    }
}
mod voice {
    pub struct Control;
    impl Control {
        pub fn cancel(&self) {}
    }
}
mod speech {
    pub fn stop() {}
    pub fn reply(_: &str) {}
}
mod brain {
    use super::*;
    use powerdive_client_core::transport::{Incoming, MemTransport, Transport, mem_pair};
    pub struct Brain;
    pub struct Pipe(MemTransport);
    impl Pipe {
        pub fn attach(&mut self, _: Arc<AtomicBool>) {}
    }
    impl Transport for Pipe {
        fn send_text(&mut self, s: String) -> Result<(), String> {
            self.0.send_text(s)
        }
        fn send_binary(&mut self, _: Vec<u8>) -> Result<(), String> {
            Ok(())
        }
        fn recv(&mut self, t: Duration) -> Result<Option<Incoming>, String> {
            self.0.recv(t)
        }
    }
    impl Brain {
        pub fn start(
            settings: &settings::Settings,
            _: Option<&library::Routine>,
            stop: Arc<AtomicBool>,
        ) -> Result<(Brain, Pipe), String> {
            let (client, mut peer) = mem_pair();
            let spec = settings.spec();
            std::thread::spawn(move || {
                let mut table = Value::Null;
                let mut active = false;
                let mut sent = false;
                let mut results = std::collections::HashSet::new();
                while !stop.load(Ordering::Acquire) {
                    let event = match peer.recv(Duration::from_millis(50)) {
                        Ok(Some(Incoming::Text(t))) => serde_json::from_str::<Value>(&t).unwrap(),
                        Ok(None) => continue,
                        _ => break,
                    };
                    let data = &event["data"];
                    let mut send = |kind: &str, d: Value| {
                        peer.send_text(
                            json!({"type":kind,"id":"evt","session":"bench","ts":1.0,"data":d})
                                .to_string(),
                        )
                        .is_ok()
                    };
                    let task = |state: &str| json!({"task_id":"fixture","state":state,"origin":"user","title":"Fixture"});
                    match event["type"].as_str().unwrap_or_default() {
                        "session.create" => {
                            send(
                                "session.created",
                                json!({"session":"bench","brain":"script","provider":spec,"decider":"local"}),
                            );
                        }
                        "input.text.append" => {
                            active = true;
                            send("task.updated", task("active"));
                        }
                        "ax.elements" if data["elements"].is_array() => table = data.clone(),
                        "computer.command.results" => {
                            for r in data["results"].as_array().unwrap() {
                                if r["ok"] != true {
                                    send("task.updated", task("stopped"));
                                    return;
                                }
                                results.insert(r["cmd_id"].clone());
                            }
                            if results.contains(&json!("fill")) && results.contains(&json!("press"))
                            {
                                send("task.updated", task("done"));
                                return;
                            }
                        }
                        _ => {}
                    }
                    if active
                        && !sent
                        && let Some(elements) = table["elements"].as_array()
                    {
                        let fields: Vec<_> =
                            elements.iter().filter(|e| e["role"] == "field").collect();
                        let buttons: Vec<_> = elements
                            .iter()
                            .filter(|e| e["title"] == "Press me")
                            .collect();
                        if let ([field], [button]) = (fields.as_slice(), buttons.as_slice()) {
                            let command = |id: &str, e: &Value, line: String| json!({"cmd_id":id,"mode":"background","frame_seq":table["frame_seq"],"line":line,"element":{"table":table["table"],"n":e["n"]}});
                            sent = send(
                                "computer.commands",
                                json!({"cmds":[command("fill",field,format!("type #{} \"Powerdive\"",field["n"])),command("press",button,format!("press #{}",button["n"]))]}),
                            );
                        }
                    }
                }
            });
            Ok((Brain, Pipe(client)))
        }
    }
}
use powerdive_windows::desktop;
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};
fn main() {
    let args: Vec<_> = std::env::args().collect();
    assert_eq!(args[1], "--allow-desktop");
    let pid = args[2].parse::<u32>().unwrap();
    let app = desktop::apps()
        .into_iter()
        .find(|a| a.pid == pid && a.name.to_lowercase().contains("fixture"))
        .expect("fixture unavailable");
    let mut state = controller::State::default();
    state.settings.provider = settings::Provider::Ollama;
    state.settings.model = "script".into();
    state.settings.privacy.history = false;
    let choice = state.choices(vec![app]).unwrap().remove(0);
    let review = state
        .prepare(
            &choice.id,
            desktop::Mode::Background,
            "Enter Powerdive in Name and press Press me".into(),
        )
        .unwrap();
    let owner = controller::Controller(Arc::new(Mutex::new(state)));
    let (tx, rx) = mpsc::channel();
    owner
        .start(
            review.id,
            false,
            Arc::new(move |view| {
                let _ = tx.send(view);
            }),
        )
        .unwrap();
    let mut intervention = false;
    while let Ok(view) = rx.recv() {
        if view.confirmation.is_some() && !intervention {
            intervention = true;
            owner.lock().stop();
        }
        if !view.active {
            println!(
                "{}",
                json!({"claimed":view.status=="Completed","status":view.status,"interventions":u32::from(intervention),"model_calls":0})
            );
            break;
        }
    }
}
