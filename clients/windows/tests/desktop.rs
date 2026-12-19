//! Exercise the desktop boundary with a private in-memory pipe and no OS hooks.
use std::sync::mpsc::channel;
use std::time::Duration;

use powerdive_client_core::transport::{Incoming, MemTransport, Transport, mem_pair};
use powerdive_windows::desktop::{self, Config, Event, Mode, Scope};

const TIMEOUT: Duration = Duration::from_secs(3);

fn demo() -> Config {
    Config {
        brain: "not a URL".into(),
        scope: Scope::Demo,
        mode: Mode::DryRun,
    }
}

fn say(brain: &mut MemTransport, kind: &str, data: &str) {
    brain
        .send_text(format!(r#"{{"session":"s","type":"{kind}","data":{data}}}"#))
        .unwrap();
}

fn text(brain: &mut MemTransport, kind: &str) -> String {
    let Some(Incoming::Text(s)) = brain.recv(TIMEOUT).unwrap() else {
        panic!("expected {kind}")
    };
    assert!(s.contains(kind), "{s}");
    s
}

#[test]
fn private_transport_streams_typed_events_and_stops_during_confirmation() {
    let (client, mut brain) = mem_pair();
    let (tx, rx) = channel();
    let session = desktop::start_with_transport(demo(), client, move |e| tx.send(e).unwrap()).unwrap();
    let event = || rx.recv_timeout(TIMEOUT).unwrap();
    let create = text(&mut brain, "session.create");
    assert!(create.contains("windows") && create.contains("dry-run"));
    say(&mut brain, "session.created", r#"{"session":"s","brain":"fixture"}"#);
    assert!(matches!(brain.recv(TIMEOUT).unwrap(), Some(Incoming::Binary(_))));
    text(&mut brain, "media.frame.meta");
    assert!(matches!(event(), Event::Ready(_)));
    assert!(session.confirm("id".into(), true).is_err());
    session.prompt("hello".into()).unwrap();
    assert!(session.prompt("again".into()).is_err());
    assert!(text(&mut brain, "input.text.append").contains("hello"));
    say(
        &mut brain,
        "task.updated",
        r#"{"title":"hello","task_id":3,"state":"active"}"#,
    );
    say(&mut brain, "computer.label.updated", r#"{"label":"Working"}"#);
    say(&mut brain, "say", r#"{"text":"Hi"}"#);
    say(
        &mut brain,
        "ink.draw",
        r#"{"shape":"rect","params":{"x":3},"ttl_ms":123}"#,
    );
    say(
        &mut brain,
        "computer.commands",
        r#"{"cmds":[{"line":"click 10 10","cmd_id":"c1","frame_seq":1},{"line":"click invalid","cmd_id":"c2","frame_seq":1}]}"#,
    );
    assert!(matches!(event(), Event::Task(t) if t.state == "active"));
    assert!(matches!(event(), Event::Label(l) if l.label == "Working"));
    assert!(matches!(event(), Event::Say(s) if s.text == "Hi"));
    assert!(matches!(event(), Event::Draw(d) if d.ttl_ms == Some(123)));
    assert!(matches!(
        event(),
        Event::Result { ok: true, action: "click", observation: "planned only", .. }
    ));
    assert!(matches!(
        event(),
        Event::Result { ok: false, action: "click", observation: "executor reported failure", .. }
    ));
    assert!(text(&mut brain, "computer.command.results").contains("dry-run"));
    say(
        &mut brain,
        "confirm.request",
        r#"{"confirm_id":"id","summary":"Submit","countdown_s":60}"#,
    );
    assert!(matches!(event(), Event::Confirm(r) if r.confirm_id == "id"));
    assert!(session.confirm("another".into(), true).is_err());
    session.confirm("id".into(), true).unwrap();
    assert!(session.confirm("id".into(), true).is_err());
    assert!(text(&mut brain, "confirm.reply").contains(r#""approved":true"#));
    assert!(matches!(event(), Event::ConfirmClosed { .. }));
    say(
        &mut brain,
        "confirm.request",
        r#"{"confirm_id":"second","summary":"Submit","countdown_s":60}"#,
    );
    assert!(matches!(event(), Event::Confirm(_)));
    session.stop();
    assert!(session.confirm("second".into(), true).is_err());
    assert!(text(&mut brain, "confirm.reply").contains(r#""approved":false"#));
    let mut last = event();
    if matches!(last, Event::ConfirmClosed { .. }) {
        last = event();
    }
    assert!(matches!(last, Event::Stopped));
    session.join().unwrap();
}

#[test]
fn invalid_mode_scope_pairs_are_rejected_before_the_worker_starts() {
    for (scope, mode) in [
        (Scope::Demo, Mode::Background),
        (Scope::FullScreen { display: 1 }, Mode::Drive),
        (Scope::FullScreen { display: 1 }, Mode::Background),
        (Scope::FullScreen { display: 0 }, Mode::Guide),
    ] {
        assert!(desktop::start_with_transport(Config { scope, mode, ..demo() }, mem_pair().0, |_| {}).is_err());
    }
}

#[test]
fn desktop_rejects_unsolicited_commands() {
    let (client, mut brain) = mem_pair();
    let (tx, rx) = channel();
    let session = desktop::start_with_transport(demo(), client, move |e| tx.send(e).unwrap()).unwrap();
    text(&mut brain, "session.create");
    say(&mut brain, "session.created", r#"{"session":"s","brain":"fixture"}"#);
    assert!(matches!(brain.recv(TIMEOUT).unwrap(), Some(Incoming::Binary(_))));
    text(&mut brain, "media.frame.meta");
    assert!(matches!(rx.recv_timeout(TIMEOUT).unwrap(), Event::Ready(_)));
    say(
        &mut brain,
        "computer.commands",
        r#"{"cmds":[{"line":"click 10 10","cmd_id":"c1","frame_seq":1}]}"#,
    );
    assert!(matches!(rx.recv_timeout(TIMEOUT).unwrap(), Event::Error(_)));
    assert!(matches!(rx.recv_timeout(TIMEOUT).unwrap(), Event::Stopped));
    assert!(session.join().is_err());
}

#[test]
fn stop_interrupts_a_stalled_handshake() {
    let (client, mut brain) = mem_pair();
    let (tx, rx) = channel();
    let session = desktop::start_with_transport(demo(), client, move |e| tx.send(e).unwrap()).unwrap();
    text(&mut brain, "session.create");
    session.stop();
    assert!(matches!(rx.recv_timeout(TIMEOUT).unwrap(), Event::Stopped));
    session.join().unwrap();
}
