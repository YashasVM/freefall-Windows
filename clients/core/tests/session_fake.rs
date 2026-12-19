//! A whole client session against a scripted brain in memory, with the fake
//! OS backends. Nothing on this machine is captured or touched.

use std::time::{Duration, Instant};

use powerdive_client_core::fakes::{self, FakeHandles};
use powerdive_client_core::media;
use powerdive_client_core::privacy::{AxNode, CaptureScope, TargetBinding};
use powerdive_client_core::protocol::*;
use powerdive_client_core::safety::{ConfirmPolicy, Decision, UserEvent, UserEventKind};
use powerdive_client_core::transport::{Incoming, MemTransport, Transport, mem_pair};
use powerdive_client_core::{Client, ClientConfig};
use serde_json::{Value, json};

const APP: TargetBinding = TargetBinding {
    pid: 4242,
    start_time: 1,
};
const T: Duration = Duration::from_millis(200);

struct Brain(MemTransport);

impl Brain {
    fn say(&mut self, kind: &str, data: Value) {
        let env = json!({"type": kind, "id": "evt_b", "session": "s_1", "ts": 1.0, "data": data});
        self.0.send_text(env.to_string()).unwrap();
    }
    /// The next text event from the client (binary frames are returned as `media`).
    fn next(&mut self) -> (String, Value) {
        match self.0.recv(T).unwrap().expect("client sent nothing") {
            Incoming::Text(t) => {
                let v: Value = serde_json::from_str(&t).unwrap();
                (v["type"].as_str().unwrap().to_string(), v["data"].clone())
            }
            Incoming::Binary(b) => {
                let (kind, ts, seq, _) = media::decode(&b).unwrap();
                ("media".into(), json!({"kind": kind as u8, "ts": ts, "seq": seq}))
            }
            Incoming::Closed => panic!("closed"),
        }
    }
    fn expect(&mut self, kind: &str) -> Value {
        let (k, d) = self.next();
        assert_eq!(k, kind, "{d}");
        d
    }
    fn idle(&mut self) -> bool {
        self.0.recv(Duration::from_millis(20)).unwrap().is_none()
    }
}

fn session(mode: Mode, private: bool) -> (Client<MemTransport>, Brain, FakeHandles) {
    let (client_end, brain_end) = mem_pair();
    let (backends, handles) = fakes::backends(private.then_some(APP));
    let mut cfg = ClientConfig::new("powerdive-test/0.1");
    cfg.mode = mode;
    if private {
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: APP,
            name: "FixtureApp".into(),
        };
    }
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "powerdive/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    let create = brain.expect("session.create");
    assert_eq!(create["mode"], json!(mode.as_str()));
    (c, brain, handles)
}

fn command(brain: &mut Brain, c: &mut Client<MemTransport>, cmds: Value) -> Vec<Value> {
    brain.say("computer.commands", json!({ "cmds": cmds }));
    c.pump(T).unwrap();
    brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone()
}

fn button(title: &str, rect: [i64; 4], enabled: bool) -> AxNode {
    AxNode {
        role: "button".into(),
        title: Some(title.into()),
        enabled,
        owner: Some(APP),
        rect,
        ..Default::default()
    }
}

#[test]
fn frames_say_they_were_captured_after_the_inputs_before_them() {
    // The brain's settle counts a frame captured after a command's `at` as
    // showing that command, even when the frame beats the acknowledgement.
    let (mut c, mut brain, _h) = session(Mode::DryRun, false);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    let first = brain.expect("media.frame.meta")["captured"].as_f64().unwrap();
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c1", "line": "click 640 360", "frame_seq": 1, "mode": "dry-run"}]),
    );
    let at = r[0]["at"].as_f64().unwrap();
    assert!(first <= at);
    std::thread::sleep(Duration::from_millis(2));
    assert!(c.capture_once().unwrap());
    let ts = brain.expect("media")["ts"].as_f64().unwrap();
    let captured = brain.expect("media.frame.meta")["captured"].as_f64().unwrap();
    assert!(at < captured && captured <= ts, "{at} < {captured} <= {ts}");
}

#[test]
fn commands_inherit_the_batch_frame_unless_they_name_their_own() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    assert!(c.capture_once().unwrap());
    assert_eq!(brain.expect("media")["seq"], 1);
    brain.expect(ev::FRAME_META);
    let mut send = |batch| {
        brain.say(ev::COMMANDS, batch);
        c.pump(T).unwrap();
        brain.expect(ev::COMMAND_RESULTS)["results"].take()
    };

    let results = send(json!({"frame_seq": 1, "cmds": [
        {"cmd_id": "batch", "line": "click 10 20"},
        {"cmd_id": "legacy", "line": "click 10 20", "seq": 99},
        {"cmd_id": "own", "line": "click 10 20", "frame_seq": 0, "seq": 1}
    ]}));
    assert_eq!(results[0]["ok"], true, "{results}");
    assert_eq!(results[0]["observed"]["planned"][0], "mouse_move 10.5 20.5");
    assert_eq!(results[1]["ok"], true);
    assert_eq!(results[2]["error"], "no_frame_mapping");

    let results = send(json!({"frame_seq": 99, "cmds": [
        {"cmd_id": "override", "line": "click 10 20", "frame_seq": 1},
        {"cmd_id": "unavailable", "line": "click 10 20", "seq": 1}
    ]}));
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[1]["error"], "no_frame_mapping");

    let results = send(json!({"cmds": [
        {"cmd_id": "legacy", "line": "click 10 20", "seq": 1},
        {"cmd_id": "missing", "line": "click 10 20"}
    ]}));
    assert_eq!(results[0]["ok"], true);
    assert_eq!(results[1]["error"], "no_frame_mapping");
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn full_screen_dry_run_plans_and_posts_nothing() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    assert!(c.capture_once().unwrap());
    assert_eq!(brain.expect("media")["seq"], json!(1));
    let meta = brain.expect("media.frame.meta");
    assert_eq!((meta["width"].clone(), meta.get("region")), (json!(1280), None));
    assert!(brain.idle(), "no element table without a bound target");
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "click 640 360", "frame_seq": 1, "mode": "dry-run"},
            {"cmd_id": "c2", "line": "type \"hello\"", "frame_seq": 1, "mode": "dry-run"},
            {"cmd_id": "c3", "line": "say \"hi\"", "frame_seq": 1, "mode": "dry-run"},
            {"cmd_id": "c4", "line": "click 640 360", "frame_seq": 99, "mode": "dry-run"},
            {"cmd_id": "c5", "line": "click 640 360", "frame_seq": 1, "mode": "drive"},
            {"cmd_id": "c6", "line": "press #1", "frame_seq": 1, "mode": "dry-run", "element": {"table": "t1", "n": 1}},
        ]),
    );
    assert_eq!(r[0]["observed"]["via"], json!("dry-run"));
    assert_eq!(
        r[0]["observed"]["planned"],
        json!(["mouse_move 640.5 360.5", "mouse_down left", "mouse_up left"])
    );
    assert_eq!(r[1]["observed"]["planned"], json!(["unicode 5 chars"]));
    assert_eq!(r[2]["observed"]["via"], json!("noop"));
    assert_eq!(r[3]["error"], json!("no_frame_mapping"));
    assert!(r[4]["error"].as_str().unwrap().starts_with("bad_command: mode drive"));
    assert_eq!(r[5]["error"], json!("no_target_app"));
    assert!(h.posted.borrow().is_empty(), "dry-run never posts");
    assert!(h.ax_reads.borrow().is_empty(), "no app is read without a target");
}

#[test]
fn confirmations_are_denied_and_queries_never_read_other_apps() {
    let (mut c, mut brain, h) = session(Mode::DryRun, false);
    assert_eq!(c.cfg.confirm, ConfirmPolicy::Deny);
    brain.say(
        "confirm.request",
        json!({"confirm_id": "k1", "cmd_id": "c1", "summary": "press return (send)", "countdown_s": 60}),
    );
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("confirm.reply"),
        json!({"confirm_id": "k1", "approved": false})
    );
    brain.say("ax.query", json!({"query_id": "q1"}));
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("ax.result"),
        json!({"query_id": "q1", "app": null, "elements": []})
    );
    assert!(h.ax_reads.borrow().is_empty());
}

#[test]
fn confirmations_are_one_shot_expiring_and_bound_to_the_live_session() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    c.cfg.confirm = ConfirmPolicy::Prompt;
    let ask = |c: &mut Client<MemTransport>, b: &mut Brain, id: &str, seconds: f64| {
        b.say(
            ev::CONFIRM_REQUEST,
            json!({"confirm_id":id, "summary":"Submit", "countdown_s":seconds}),
        );
        c.pump(T).unwrap();
    };
    ask(&mut c, &mut brain, "r1", 600.0);
    assert_eq!(c.pending_confirmation().unwrap().countdown_s, 60.0);
    assert!(!c.confirm("wrong", true).unwrap());
    assert!(brain.idle());
    assert!(c.confirm("r1", true).unwrap());
    assert!(!c.confirm("r1", true).unwrap());
    assert_eq!(
        brain.expect(ev::CONFIRM_REPLY),
        json!({"confirm_id":"r1","approved":true})
    );
    ask(&mut c, &mut brain, "r1", 5.0);
    assert_eq!(brain.expect(ev::CONFIRM_REPLY)["approved"], false);
    ask(&mut c, &mut brain, "r2", 0.005);
    std::thread::sleep(Duration::from_millis(15));
    c.pump(Duration::ZERO).unwrap();
    assert_eq!(brain.expect(ev::CONFIRM_REPLY)["approved"], false);
    assert!(!c.confirm("r2", true).unwrap());
    ask(&mut c, &mut brain, "r3", 5.0);
    c.cfg.mode = Mode::DryRun;
    assert!(!c.confirm("r3", true).unwrap());
    assert_eq!(brain.expect(ev::CONFIRM_REPLY)["approved"], false);
    ask(&mut c, &mut brain, "r4", 5.0);
    h.alive.borrow_mut().insert(APP.pid, APP.start_time + 1);
    assert!(!c.confirm("r4", true).unwrap());
    assert_eq!(brain.expect(ev::CONFIRM_REPLY)["approved"], false);
    ask(&mut c, &mut brain, "r5", 5.0);
    c.stop().unwrap();
    assert_eq!(brain.expect(ev::CONFIRM_REPLY)["approved"], false);
    assert!(c.pending_confirmation().is_none());
    assert!(c.send_text("after stop").is_err());
}

#[test]
fn queued_approvals_are_consumed_by_command_id_in_any_order() {
    let (mut c, mut b, h) = session(Mode::Background, true);
    c.cfg.confirm = ConfirmPolicy::Prompt;
    c.capture_once().unwrap();
    b.expect("media");
    b.expect(ev::FRAME_META);
    b.expect(ev::AX_ELEMENTS);
    for id in ["a", "b"] {
        b.say(
            ev::CONFIRM_REQUEST,
            json!({"confirm_id":id,"cmd_id":id,"summary":"Save","countdown_s":5}),
        );
        c.pump(T).unwrap();
        assert!(c.confirm(id, true).unwrap());
        assert_eq!(b.expect(ev::CONFIRM_REPLY)["approved"], true);
    }
    for id in ["b", "a"] {
        let batch = json!([{"cmd_id":id,"line":"press a","frame_seq":1}]);
        assert_eq!(command(&mut b, &mut c, batch.clone())[0]["ok"], true);
        assert_eq!(command(&mut b, &mut c, batch)[0]["ok"], false);
    }
    assert_eq!(h.posted.borrow().len(), 4);
}

#[test]
fn confirmation_cannot_be_replayed_or_applied_after_denial() {
    let (mut c, mut b, h) = session(Mode::Background, true);
    c.cfg.confirm = ConfirmPolicy::Prompt;
    c.capture_once().unwrap();
    b.expect("media");
    b.expect(ev::FRAME_META);
    b.expect(ev::AX_ELEMENTS);
    for (id, approved) in [("a", false), ("b", true)] {
        let cmd_id = format!("command-{id}");
        b.say(
            ev::CONFIRM_REQUEST,
            json!({"confirm_id":id, "cmd_id":cmd_id, "summary":"Save", "countdown_s":5}),
        );
        c.pump(T).unwrap();
        assert!(c.confirm(id, approved).unwrap());
        assert_eq!(b.expect(ev::CONFIRM_REPLY)["approved"], approved);
        let batch = json!([{"cmd_id":cmd_id, "line":"press a", "frame_seq":1}]);
        assert_eq!(command(&mut b, &mut c, batch.clone())[0]["ok"], approved);
        assert_eq!(command(&mut b, &mut c, batch)[0]["ok"], false);
    }
    assert_eq!(h.posted.borrow().len(), 2, "one key-down and key-up");
}

#[test]
fn confirmations_deny_on_conflict_cancellation_or_scope_change() {
    let (mut c, mut brain, _) = session(Mode::DryRun, false);
    c.cfg.confirm = ConfirmPolicy::Prompt;
    let ask = |c: &mut Client<MemTransport>, b: &mut Brain, id: &str| {
        b.say(
            ev::CONFIRM_REQUEST,
            json!({"confirm_id":id, "summary":"Save", "countdown_s":5}),
        );
        c.pump(T).unwrap();
    };
    ask(&mut c, &mut brain, "one");
    ask(&mut c, &mut brain, "two");
    for id in ["one", "two"] {
        assert_eq!(
            brain.expect(ev::CONFIRM_REPLY),
            json!({"confirm_id":id,"approved":false})
        );
    }
    assert!(c.pending_confirmation().is_none());
    ask(&mut c, &mut brain, "three");
    brain.say(ev::LABEL_UPDATED, json!({"label":"Paused"}));
    c.pump(T).unwrap();
    assert_eq!(brain.expect(ev::CONFIRM_REPLY)["approved"], false);
    ask(&mut c, &mut brain, "four");
    c.cfg.scope = CaptureScope::FullScreen { display: 2 };
    assert!(!c.confirm("four", true).unwrap());
    assert_eq!(brain.expect(ev::CONFIRM_REPLY)["approved"], false);
}

#[test]
fn mismatched_session_ids_never_dispatch() {
    let (mut c, mut b, h) = session(Mode::Background, true);
    b.0.send_text(encode(
        ev::COMMANDS,
        Some("wrong"),
        0.0,
        2,
        &json!({"cmds":[{"cmd_id":"c1","line":"press a","frame_seq":1}]}),
    ))
    .unwrap();
    assert!(c.pump(T).unwrap_err().contains("another session"));
    assert!(h.posted.borrow().is_empty());
    let (client, brain) = mem_pair();
    let mut c = Client::new(ClientConfig::new("test"), client, fakes::backends(None).0);
    let mut b = Brain(brain);
    b.say(ev::SESSION_CREATED, json!({"session":"s_2","brain":"test"}));
    assert!(c.start(T).unwrap_err().contains("handshake"));
}

#[test]
fn private_background_session_acts_on_the_target_without_the_pointer() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    h.tree.borrow_mut().extend([
        button("Search", [600, 300, 80, 30], true),
        button("Later", [100, 100, 80, 30], false),
    ]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    let meta = brain.expect("media.frame.meta");
    assert_eq!(meta["region"], json!([92.0, 92.0, 816.0, 516.0]));
    assert_eq!(meta["windows"], json!(1));
    let table = brain.expect("ax.elements");
    assert_eq!(table["table"], json!("t1"));
    assert_eq!(table["elements"][0]["title"], json!("Search"));
    assert_eq!(table["elements"][1]["enabled"], json!(false));
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    assert_eq!(brain.expect("ax.elements")["unchanged"], json!(true));

    let el = |n| json!({"table": "t1", "n": n});
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "press #1", "frame_seq": 2, "mode": "background", "element": el(1)},
            {"cmd_id": "c2", "line": "type #1 \"Jev\"", "frame_seq": 2, "mode": "background", "element": el(1)},
            {"cmd_id": "c3", "line": "press #2", "frame_seq": 2, "mode": "background", "element": el(2)},
            {"cmd_id": "c4", "line": "press #1", "frame_seq": 2, "mode": "background", "element": {"table": "t9", "n": 1}},
            {"cmd_id": "c5", "line": "click 10 10", "frame_seq": 2, "mode": "background"},
        ]),
    );
    assert_eq!(r[0]["observed"]["via"], json!("ax-press"));
    assert_eq!(r[1]["observed"]["via"], json!("ax-insert"));
    assert_eq!(r[2]["error"], json!("element_disabled"));
    assert_eq!(r[3]["error"], json!("stale_target"));
    assert_eq!(r[4]["observed"]["via"], json!("pid-events"));
    assert_eq!(h.acted.borrow().len(), 2);
    assert!(h.posted.borrow().iter().all(|(m, _)| *m == Mode::Background));

    // The element moved: the old table no longer holds.
    h.tree.borrow_mut()[0].rect = [10, 10, 80, 30];
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c6", "line": "press #1", "frame_seq": 2, "mode": "background", "element": el(1)}]),
    );
    assert_eq!(r[0]["error"], json!("stale_target"));
    // Queries answer with the target's elements only.
    brain.say("ax.query", json!({"query_id": "q1"}));
    c.pump(T).unwrap();
    let res = brain.expect("ax.result");
    assert_eq!(res["app"], json!("FixtureApp"));
    assert_eq!(res["elements"].as_array().unwrap().len(), 2);
    assert!(h.ax_reads.borrow().iter().all(|b| *b == APP));
}

#[test]
fn private_capture_stops_for_good_when_the_pid_is_reused() {
    let (mut c, mut brain, h) = session(Mode::DryRun, true);
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    h.alive.borrow_mut().insert(APP.pid, 999); // same pid, another process
    assert!(!c.capture_once().unwrap());
    h.alive.borrow_mut().insert(APP.pid, APP.start_time);
    assert!(!c.capture_once().unwrap(), "latched");
    assert!(brain.idle(), "nothing sent after the guard tripped");
    assert_eq!(*h.grabs.borrow(), 2);
    assert!(c.log.iter().any(|l| l.contains("pid was reused")));
}

#[test]
fn escape_twice_nacks_and_stops_every_later_command() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    c.capture_once().unwrap();
    while !brain.idle() {}
    let esc = |t| UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        tag: 0,
        t,
    };
    assert_eq!(c.on_user_event(esc(1.0)).unwrap(), Decision::Ignore);
    assert_eq!(c.on_user_event(esc(1.4)).unwrap(), Decision::KillAll);
    assert_eq!(
        brain.expect("computer.input.nack"),
        json!({"scope": "escape", "cmd_ids": [], "released": []})
    );
    assert!(c.stopped());
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "c1", "line": "click 10 10", "frame_seq": 1, "mode": "background"}]),
    );
    assert_eq!(r[0]["ok"], json!(false));
    assert!(h.posted.borrow().is_empty());
    assert!(!c.capture_once().unwrap());
}

#[test]
fn guide_mode_refuses_every_acting_command_and_posts_nothing() {
    let (mut c, mut brain, h) = session(Mode::Guide, true);
    h.tree.borrow_mut().push(button("Search", [600, 300, 80, 30], true));
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    let el = json!({"table": "t1", "n": 1});
    // A brain (buggy or compromised) sending acting lines in guide: every one refused here.
    let r = command(
        &mut brain,
        &mut c,
        json!([
            {"cmd_id": "c1", "line": "click 10 10", "frame_seq": 1, "mode": "guide"},
            {"cmd_id": "c2", "line": "press return", "frame_seq": 1},
            {"cmd_id": "c3", "line": "type \"hi\"", "frame_seq": 1, "mode": "guide"},
            {"cmd_id": "c4", "line": "press #1", "frame_seq": 1, "mode": "guide", "element": el},
            {"cmd_id": "c5", "line": "focus #1", "frame_seq": 1, "mode": "guide", "element": el},
            {"cmd_id": "c6", "line": "scroll 10 10 0 3", "frame_seq": 1, "mode": "guide"},
            {"cmd_id": "c7", "line": "say \"It is the blue button\"", "frame_seq": 1, "mode": "guide"},
        ]),
    );
    for res in &r[..6] {
        assert_eq!(res["ok"], json!(false), "{res}");
        assert_eq!(res["error"], json!("bad_command: guide mode never acts"), "{res}");
    }
    assert_eq!(r[6]["observed"]["via"], json!("noop"), "say is not input");
    assert!(h.posted.borrow().is_empty(), "nothing posted in guide");
    assert!(h.acted.borrow().is_empty(), "no accessibility action in guide");
}

#[test]
fn windows_private_session_announces_the_selected_display_before_the_first_frame() {
    use powerdive_client_core::backend::{Capture, Frame};
    use powerdive_client_core::privacy::{CapturePlan, WindowInfo};

    struct Screens(fakes::FakeCapture, std::rc::Rc<std::cell::Cell<f64>>);

    impl Capture for Screens {
        fn displays(&self) -> Vec<DisplayInfo> {
            let screen = |id, origin| DisplayInfo {
                id,
                origin,
                ..self.0.display.clone()
            };
            vec![
                screen(1, [0.0, 0.0]),
                screen(3, [1280.0, 0.0]),
                screen(7, [-1280.0, -200.0]),
            ]
        }
        fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
            let d = self.displays().into_iter().find(|d| d.id == display)?;
            Some([d.origin[0], d.origin[1], d.width_pt, d.height_pt])
        }
        fn windows(&self) -> Vec<WindowInfo> {
            vec![WindowInfo {
                owner: APP,
                rect: [self.1.get(), -200.0, 1280.0, 800.0],
                on_screen: true,
            }]
        }
        fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
            self.0.grab(display, plan)
        }
    }

    let (client_end, brain_end) = mem_pair();
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "test"}));
    let (mut backends, h) = fakes::backends(Some(APP));
    let window_x = std::rc::Rc::new(std::cell::Cell::new(-1280.0));
    backends.capture = Box::new(Screens(
        fakes::FakeCapture {
            owner: Some(APP),
            ..Default::default()
        },
        window_x.clone(),
    ));
    let mut cfg = ClientConfig::new("powerdive-windows/0.1");
    cfg.scope = CaptureScope::Private {
        display: 7,
        binding: APP,
        name: "FixtureApp".into(),
    };
    let mut c = Client::new(cfg, client_end, backends);
    c.start(T).unwrap();
    let create: SessionCreate = serde_json::from_value(brain.expect("session.create")).unwrap();
    assert_eq!(create.displays.iter().map(|d| d.id).collect::<Vec<_>>(), [7, 1, 3]);
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    let meta = brain.expect("media.frame.meta");
    assert_eq!(meta["display"], 7);
    assert_eq!(meta["region"], json!([-1280.0, -200.0, 1280.0, 800.0]));
    brain.expect("ax.elements");
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id": "p", "line": "click 10 10", "frame_seq": 1, "mode": "dry-run"}]),
    );
    assert_eq!(r[0]["observed"]["planned"][0], "mouse_move -1269.5 -189.5");
    window_x.set(0.0);
    let old_click = json!([{"cmd_id":"after-move","line":"click 10 10","frame_seq":1}]);
    assert_eq!(
        command(&mut brain, &mut c, old_click.clone())[0]["error"],
        "stale_target"
    );
    window_x.set(-1280.0);
    assert_eq!(command(&mut brain, &mut c, old_click)[0]["error"], "no_frame_mapping");
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn session_create_carries_the_platform() {
    let (client_end, brain_end) = mem_pair();
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "powerdive/0.2"}));
    let mut c = Client::new(
        ClientConfig::new("powerdive-windows/0.1"),
        client_end,
        fakes::backends(None).0,
    );
    c.start(Duration::from_secs(1)).unwrap();
    assert_eq!(brain.expect("session.create")["platform"], json!("windows"));
    let (_, mut brain2) = {
        let (client_end, brain_end) = mem_pair();
        let mut b = Brain(brain_end);
        b.say("session.created", json!({"session": "s_1", "brain": "powerdive/0.2"}));
        let mut c = Client::new(
            ClientConfig::new("powerdive-test/0.1"),
            client_end,
            fakes::backends(None).0,
        );
        c.start(Duration::from_secs(1)).unwrap();
        (c, b)
    };
    assert_eq!(
        brain2.expect("session.create").get("platform"),
        None,
        "absent means macos"
    );
}

fn drive_session() -> (Client<MemTransport>, Brain, FakeHandles) {
    let (client_end, brain_end) = mem_pair();
    let (backends, handles) = fakes::backends(None);
    let mut cfg = ClientConfig::new("powerdive-test/0.1");
    cfg.mode = Mode::Drive;
    cfg.drive_consent = true;
    let mut brain = Brain(brain_end);
    brain.say("session.created", json!({"session": "s_1", "brain": "powerdive/0.2"}));
    let mut c = Client::new(cfg, client_end, backends);
    c.start(Duration::from_secs(1)).unwrap();
    brain.expect("session.create");
    assert!(c.capture_once().unwrap());
    while !brain.idle() {}
    (c, brain, handles)
}

fn cmd(id: &str, line: &str) -> Value {
    json!({"cmd_id": id, "line": line, "frame_seq": 1, "mode": "drive"})
}

/// A monitor that hands out one batch of user events per poll, in order.
fn monitor(polls: Vec<Vec<UserEvent>>) -> Box<dyn FnMut() -> Vec<UserEvent>> {
    let mut polls = polls.into_iter();
    Box::new(move || polls.next().unwrap_or_default())
}

const CLICK: UserEvent = UserEvent {
    kind: UserEventKind::MouseDown,
    tag: 0,
    t: 1.0,
};

fn esc(t: f64) -> UserEvent {
    UserEvent {
        kind: UserEventKind::KeyDown { escape: true },
        tag: 0,
        t,
    }
}

#[test]
fn escape_twice_releases_what_the_agent_holds() {
    let (mut c, mut brain, h) = drive_session();
    let r = command(
        &mut brain,
        &mut c,
        json!([cmd("c1", "hold control"), cmd("c2", "hold mouse")]),
    );
    assert!(r.iter().all(|r| r["ok"] == json!(true)), "{r:?}");
    assert_eq!(h.held.borrow().names(), ["control", "mouse_left"]);
    c.on_user_event(esc(1.0)).unwrap();
    // The first Esc while the agent holds keys is already a takeover: it lets go.
    let first = brain.expect("computer.input.nack");
    assert_eq!(first["scope"], json!("user-input"));
    assert_eq!(first["released"], json!(["control", "mouse_left"]));
    assert_eq!(c.on_user_event(esc(1.3)).unwrap(), Decision::KillAll);
    assert_eq!(brain.expect("computer.input.nack")["scope"], json!("escape"));
    assert!(h.held.borrow().is_empty());
    let posted = h.posted.borrow();
    let tail: Vec<String> = posted.iter().rev().take(2).map(|(_, e)| e.to_string()).collect();
    assert_eq!(
        tail,
        ["key_up control", "mouse_up left"],
        "button up, then the key, actually posted"
    );
}

#[test]
fn a_stop_mid_drag_lets_go_where_the_button_went_down() {
    // Esc twice, a takeover or exit while the agent drags: letting go over
    // whatever the pointer was dragged onto would fire it.
    let lines = ["move 10 72", "hold mouse", "move 640 360"];
    for stop in ["esc", "exit"] {
        let (mut c, mut brain, h) = drive_session();
        let batch: Vec<Value> = lines
            .iter()
            .enumerate()
            .map(|(i, l)| cmd(&format!("c{i}"), l))
            .collect();
        let r = command(&mut brain, &mut c, json!(batch));
        assert!(r.iter().all(|r| r["ok"] == json!(true)), "{r:?}");
        let down = h.posted.borrow()[0].1.to_string(); // the move before the button went down
        if stop == "esc" {
            c.on_user_event(esc(1.0)).unwrap();
        } else {
            drop(c);
        }
        let posted = h.posted.borrow();
        let tail: Vec<String> = posted.iter().rev().take(2).rev().map(|(_, e)| e.to_string()).collect();
        assert_eq!(tail, [down.as_str(), "mouse_up left"], "{stop}");
        assert!(h.held.borrow().is_empty());
    }
    // The brain's own `release all` ends the drag where the pointer is.
    let (mut c, mut brain, h) = drive_session();
    let mut batch: Vec<Value> = lines
        .iter()
        .enumerate()
        .map(|(i, l)| cmd(&format!("c{i}"), l))
        .collect();
    batch.push(cmd("c9", "release all"));
    command(&mut brain, &mut c, json!(batch));
    let posted: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
    assert_eq!(posted.len(), 4, "{posted:?}"); // no move back
    assert_eq!(posted[3], "mouse_up left");
}

#[test]
fn takeover_fires_while_a_batch_runs_and_the_rest_never_runs() {
    let (mut c, mut brain, h) = drive_session();
    // Nothing before c1; the user clicks before c2.
    c.set_user_monitor(monitor(vec![vec![], vec![CLICK]]));
    brain.say(
        "computer.commands",
        json!({"cmds": [cmd("c1", "hold shift"), cmd("c2", "press a"), cmd("c3", "press b")]}),
    );
    c.pump(T).unwrap();
    let nack = brain.expect("computer.input.nack");
    assert_eq!(
        nack,
        json!({"scope": "user-input", "cmd_ids": ["c2", "c3"], "released": ["shift"]})
    );
    let results = brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(results[0]["ok"], json!(true));
    for r in &results[1..] {
        assert_eq!(r["error"], json!("bad_command: interrupted by the user"));
    }
    let keys: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
    assert_eq!(
        keys,
        ["key_down shift", "key_up shift"],
        "c2 and c3 never posted, shift let go"
    );
}

#[test]
fn escape_twice_mid_batch_stops_before_the_next_command_in_any_mode() {
    // Background: takeover is off, Esc twice still stops the batch at once.
    let (mut c, mut brain, h) = session(Mode::Background, true);
    c.capture_once().unwrap();
    while !brain.idle() {}
    c.set_user_monitor(monitor(vec![vec![], vec![esc(1.0), esc(1.2)]]));
    let bg = |id: &str, n: u32| json!({"cmd_id": id, "line": format!("click {n} {n}"), "frame_seq": 1, "mode": "background"});
    brain.say(
        "computer.commands",
        json!({"cmds": [bg("c1", 10), bg("c2", 20), bg("c3", 30)]}),
    );
    c.pump(T).unwrap();
    assert_eq!(
        brain.expect("computer.input.nack"),
        json!({"scope": "escape", "cmd_ids": ["c2", "c3"], "released": []})
    );
    let results = brain.expect("computer.command.results")["results"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        results.iter().map(|r| r["ok"].as_bool().unwrap()).collect::<Vec<_>>(),
        [true, false, false]
    );
    assert!(c.stopped());
    assert_eq!(h.posted.borrow().len(), 3, "only c1's move, down and up");
    // Every later batch is refused.
    let r = command(&mut brain, &mut c, json!([bg("c4", 40)]));
    assert_eq!(r[0]["error"], json!("bad_command: stopped by the user"));
    assert_eq!(h.posted.borrow().len(), 3);
}

#[test]
fn the_runner_loop_sees_takeover_while_the_agent_holds_a_key() {
    // Between brain messages nothing is in flight; a held key still makes the agent busy.
    let (mut c, mut brain, h) = drive_session();
    command(&mut brain, &mut c, json!([cmd("c1", "hold control")]));
    c.set_user_monitor(monitor(vec![vec![CLICK]]));
    assert_eq!(c.poll_user().unwrap(), Decision::Interrupt);
    assert_eq!(brain.expect("computer.input.nack")["released"], json!(["control"]));
    assert!(h.held.borrow().is_empty());
    // Nothing held, nothing in flight: a click is the user's own business.
    c.set_user_monitor(monitor(vec![vec![CLICK]]));
    assert_eq!(c.poll_user().unwrap(), Decision::Ignore);
}

#[test]
fn background_mode_never_takes_over_but_esc_twice_still_stops() {
    let (mut c, mut brain, h) = session(Mode::Background, true);
    c.capture_once().unwrap();
    while !brain.idle() {}
    c.set_user_monitor(monitor(vec![vec![], vec![CLICK], vec![CLICK]]));
    let bg = |id: &str, line: &str| json!({"cmd_id": id, "line": line, "frame_seq": 1, "mode": "background"});
    let r = command(
        &mut brain,
        &mut c,
        json!([bg("c1", "click 10 10"), bg("c2", "click 20 20")]),
    );
    assert!(
        r.iter().all(|r| r["ok"] == json!(true)),
        "the user keeps working elsewhere: {r:?}"
    );
    assert_eq!(h.posted.borrow().len(), 6);
    c.set_user_monitor(monitor(vec![vec![esc(2.0), esc(2.2)]]));
    assert_eq!(c.poll_user().unwrap(), Decision::KillAll);
    assert!(c.stopped());
}

#[test]
fn a_failed_post_releases_and_so_do_release_all_and_exit() {
    let (mut c, mut brain, h) = drive_session();
    // Windows cuts the post short after the first event of `press control+c`.
    *h.fail_after.borrow_mut() = Some(1);
    let r = command(&mut brain, &mut c, json!([cmd("c1", "press control+c")]));
    assert_eq!(r[0]["ok"], json!(false));
    assert!(h.held.borrow().is_empty(), "control was let go");
    assert!(
        h.released.borrow().contains(&vec!["control".to_string()]),
        "{:?}",
        h.released.borrow()
    );
    assert_eq!(h.posted.borrow().last().unwrap().1.to_string(), "key_up control");
    // `release all` lets go of everything.
    command(&mut brain, &mut c, json!([cmd("c2", "hold shift")]));
    let r = command(&mut brain, &mut c, json!([cmd("c3", "release all")]));
    assert_eq!(r[0]["observed"]["released"], json!(["shift"]));
    // Exit (or an error unwinding the client) lets go too.
    command(&mut brain, &mut c, json!([cmd("c4", "hold option")]));
    drop(c);
    assert_eq!(h.released.borrow().last().unwrap(), &vec!["option".to_string()]);
    assert!(h.held.borrow().is_empty());
}

#[test]
fn open_is_planned_in_dry_run_and_never_leaves_the_target() {
    let open = |name: &str, mode: &str| json!([{"cmd_id": "c1", "line": format!("open \"{name}\""), "frame_seq": 1, "mode": mode}]);
    let (mut c, mut brain, _) = session(Mode::DryRun, false);
    let r = command(&mut brain, &mut c, open("Notepad", "dry-run"));
    assert_eq!(r[0]["observed"], json!({"via": "dry-run", "planned": ["open"]}));
    let (mut c, mut brain, h) = session(Mode::Background, true);
    let r = command(&mut brain, &mut c, open("Notepad", "background"));
    assert_eq!(r[0]["error"], json!("off_target_app"));
    let r = command(&mut brain, &mut c, open("fixtureapp.exe", "background"));
    assert_eq!(
        r[0]["error"],
        json!("bad_command: this client cannot open apps or folders yet")
    );
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn client_state_never_names_another_app() {
    let (mut c, mut brain, _) = session(Mode::DryRun, true);
    let other = TargetBinding { pid: 7, start_time: 7 };
    c.send_state(vec![], Point { x: 1.0, y: 2.0 }, Some(other)).unwrap();
    assert_eq!(brain.expect("client.state")["frontmost_app"], Value::Null);
    c.send_state(vec![], Point { x: 1.0, y: 2.0 }, Some(APP)).unwrap();
    assert_eq!(brain.expect("client.state")["frontmost_app"], json!("FixtureApp"));
}

#[test]
fn a_wait_holds_back_later_commands_and_the_session_stays_responsive() {
    let (mut c, mut brain, _) = session(Mode::DryRun, false);
    let ids = |v: Value| -> Vec<Value> {
        let results = v["results"].as_array().unwrap();
        results.iter().map(|r| r["cmd_id"].clone()).collect()
    };
    let start = Instant::now();
    let line = |id: &str, line: &str| json!({"cmd_id": id, "line": line});
    brain.say(
        "computer.commands",
        json!({"cmds": [line("c1", "say \"a\""), line("c2", "wait 150"), line("c3", "say \"b\"")]}),
    );
    c.pump(T).unwrap();
    assert_eq!(ids(brain.expect("computer.command.results")), ["c1"]);
    // Frames, queries and more commands are handled while it waits.
    assert!(c.capture_once().unwrap());
    brain.expect("media");
    brain.expect("media.frame.meta");
    brain.say("ax.query", json!({"query_id": "q1"}));
    c.pump(T).unwrap();
    brain.expect("ax.result");
    brain.say("computer.commands", json!({"cmds": [line("c4", "say \"c\"")]}));
    c.pump(T).unwrap();
    assert!(brain.idle(), "c4 keeps its place in the queue");
    while c.results.len() < 4 {
        c.pump(Duration::from_secs(5)).unwrap(); // returns when the wait is over, not after 5 s
    }
    let took = start.elapsed();
    assert!(
        took >= Duration::from_millis(150) && took < Duration::from_secs(3),
        "{took:?}"
    );
    assert_eq!(ids(brain.expect("computer.command.results")), ["c2", "c3", "c4"]);
}

#[test]
fn stop_cuts_a_wait_short_and_drops_what_follows() {
    let batch = json!({"cmds": [cmd("c1", "hold shift"), cmd("c2", "wait 60"), cmd("c3", "press a")]});
    let (mut c, mut brain, h) = drive_session();
    brain.say("computer.commands", batch.clone());
    c.pump(T).unwrap();
    brain.expect("computer.command.results");
    assert_eq!(c.on_user_event(CLICK).unwrap(), Decision::Interrupt);
    assert_eq!(
        brain.expect("computer.input.nack"),
        json!({"scope": "user-input", "cmd_ids": ["c2", "c3"], "released": ["shift"]})
    );
    let refused = brain.expect("computer.command.results")["results"].clone();
    assert_eq!(refused[1]["error"], json!("bad_command: interrupted by the user"));

    // The brain ends the task: nothing is sent back, and Shift comes up.
    brain.say("computer.commands", batch);
    c.pump(T).unwrap();
    brain.expect("computer.command.results");
    brain.say("computer.label.updated", json!({"label": "Paused"}));
    std::thread::sleep(Duration::from_millis(80)); // the wait is over too, but the task ended first
    c.pump(T).unwrap();
    c.pump(Duration::ZERO).unwrap();
    assert!(brain.idle());
    let posted: Vec<String> = h.posted.borrow().iter().map(|(_, e)| e.to_string()).collect();
    let once = ["key_down shift", "key_up shift"];
    assert_eq!(posted, [once, once].concat(), "never `press a`");
}

#[test]
fn managed_drive_releases_before_confirmation_and_stays_stopped_after_takeover() {
    let (c, mut brain, h) = drive_session();
    let mut c = c.require_local_prompt();
    c.cfg.confirm = ConfirmPolicy::Prompt;
    c.send_text("test").unwrap();
    brain.expect(ev::INPUT_TEXT_APPEND);
    assert_eq!(
        command(&mut brain, &mut c, json!([cmd("c1", "hold control")]))[0]["ok"],
        true
    );
    assert_eq!(h.held.borrow().names(), ["control"]);
    brain.say(
        ev::CONFIRM_REQUEST,
        json!({"confirm_id":"a","summary":"Save","countdown_s":30}),
    );
    c.pump(T).unwrap();
    assert!(h.held.borrow().is_empty());
    assert_eq!(
        c.on_user_event(CLICK).unwrap(),
        Decision::Ignore,
        "user may click the confirmation"
    );
    assert!(c.confirm("a", true).unwrap());
    assert_eq!(brain.expect(ev::CONFIRM_REPLY)["approved"], true);
    assert_eq!(c.on_user_event(CLICK).unwrap(), Decision::Interrupt);
    assert!(c.stopped());
    brain.expect(ev::INPUT_NACK);
    let posted = h.posted.borrow().len();
    assert_eq!(
        command(&mut brain, &mut c, json!([cmd("late", "press x")]))[0]["ok"],
        false
    );
    assert_eq!(posted, h.posted.borrow().len());
}

#[test]
fn private_guide_negotiates_draw_uses_the_named_table_and_honors_escape_and_pause() {
    use powerdive_client_core::draw::{Drawing, Feedback, Overlay, Shape};
    use std::{cell::RefCell, rc::Rc};

    #[derive(Default)]
    struct Board {
        marks: Rc<RefCell<Vec<Drawing>>>,
        notices: Vec<Feedback>,
    }
    impl Overlay for Board {
        fn draw(&mut self, d: Drawing) -> Result<(), String> {
            self.marks.borrow_mut().push(d);
            Ok(())
        }
        fn clear_user(&mut self) -> Result<(), String> {
            if !self.marks.borrow().is_empty() {
                self.marks.borrow_mut().clear();
                self.notices.push(Feedback {
                    kind: "cleared",
                    by: "user",
                    ids: vec![],
                });
            }
            Ok(())
        }
        fn feedback(&mut self) -> Result<Vec<Feedback>, String> {
            Ok(std::mem::take(&mut self.notices))
        }
    }
    let (client, server) = mem_pair();
    let (b, h) = fakes::backends(Some(APP));
    h.tree.borrow_mut().push(button("Next", [102, 57, 55, 18], true));
    let mut cfg = ClientConfig::new("powerdive-windows/0.1");
    cfg.mode = Mode::Guide;
    cfg.scope = CaptureScope::Private {
        binding: APP,
        display: 1,
        name: "fixture".into(),
    };
    let board = Board::default();
    let marks = board.marks.clone();
    let mut c = Client::new(cfg, client, b).with_overlay(Box::new(board)).unwrap();
    let mut brain = Brain(server);
    brain.say(ev::SESSION_CREATED, json!({"session":"s_1","brain":"fixture"}));
    c.start(T).unwrap();
    assert_eq!(
        brain.expect(ev::SESSION_CREATE)["capabilities"],
        json!(["ax.query", "ax.elements", "draw"])
    );
    c.capture_once().unwrap();
    brain.expect("media");
    let meta = brain.expect(ev::FRAME_META);
    let table = brain.expect(ev::AX_ELEMENTS);
    let element = json!({"table":table["table"],"n":1});
    let cmds = json!([
        {"cmd_id":"point","line":"point 0 0 \"here\"","frame_seq":1},
        {"cmd_id":"el","line":"arrow #1 \"Next\"","element":element,"frame_seq":1},
        {"cmd_id":"other","line":"point #2","element":element,"frame_seq":1},
        {"cmd_id":"no","line":"point 45 55","frame_seq":0},
        {"cmd_id":"act","line":"click 42 23","frame_seq":1},
    ]);
    let results = command(&mut brain, &mut c, cmds);
    assert_eq!(results[0]["observed"]["via"], "overlay");
    assert_eq!(results[1]["observed"]["via"], "overlay");
    assert_eq!(results[2]["ok"], false);
    assert_eq!(results[3]["error"], "no_frame_mapping");
    assert_eq!(results[4]["ok"], false);
    assert_eq!(marks.borrow().len(), 2);
    assert_eq!(meta["region"], json!([92., 92., 816., 516.]));
    assert_eq!(marks.borrow()[0].place.anchor, [92. + 408. / 1280., 92. + 258. / 800.]);
    assert_eq!(
        marks.borrow()[1].element.as_ref().unwrap().title.as_deref(),
        Some("Next")
    );
    h.tree.borrow_mut()[0].secure = true;
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id":"changed","line":"point #1","element":element,"frame_seq":1}]),
    );
    assert_eq!(r[0]["error"], "stale_target");
    brain.say(
        ev::INK_DRAW,
        json!({"shape":"rect","params":{"x":34,"y":56,"w":32,"h":4},"ttl_ms":650}),
    );
    c.pump(T).unwrap();
    assert_eq!(marks.borrow()[2].spec.shape, Shape::Box);
    assert_eq!(marks.borrow()[2].spec.ttl_ms, 650);
    c.on_user_event(UserEvent {
        tag: powerdive_client_core::safety::EVENT_TAG,
        ..esc(0.1)
    })
    .unwrap();
    assert_eq!(marks.borrow().len(), 3);
    assert_eq!(c.on_user_event(esc(0.2)).unwrap(), Decision::Ignore);
    assert!(marks.borrow().is_empty());
    assert_eq!(brain.expect(ev::DRAW_EVENT)["kind"], "cleared");
    c.set_drawing_paused(true).unwrap();
    assert_eq!(brain.expect(ev::DRAW_EVENT)["kind"], "paused");
    let r = command(
        &mut brain,
        &mut c,
        json!([{"cmd_id":"paused","line":"point 40 50","frame_seq":1}]),
    );
    assert!(r[0]["error"].as_str().unwrap().starts_with("draw_paused"));
    c.set_drawing_paused(false).unwrap();
    assert_eq!(brain.expect(ev::DRAW_EVENT)["kind"], "resumed");
    assert_eq!(c.on_user_event(esc(0.4)).unwrap(), Decision::KillAll);
    assert!(c.stopped());
    assert!(h.posted.borrow().is_empty() && h.acted.borrow().is_empty());
}

#[test]
fn overlay_layout_check_throttles_and_cleans_up_overlay_and_holds_on_change() {
    use powerdive_client_core::backend::{Capture, Frame};
    use powerdive_client_core::draw::{Drawing, Feedback, Overlay};
    use powerdive_client_core::privacy::{CapturePlan, WindowInfo};
    use std::{cell::Cell, rc::Rc};

    struct LayoutCapture {
        inner: fakes::FakeCapture,
        checks: Rc<Cell<u32>>,
        broken: Rc<Cell<bool>>,
    }
    impl Capture for LayoutCapture {
        fn displays(&self) -> Vec<DisplayInfo> {
            self.inner.displays()
        }
        fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
            self.inner.display_bounds(display)
        }
        fn windows(&self) -> Vec<WindowInfo> {
            self.inner.windows()
        }
        fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
            self.inner.grab(display, plan)
        }
        fn validate_layout(&self) -> Result<(), String> {
            self.checks.set(self.checks.get() + 1);
            if self.broken.get() {
                Err("capture: display layout changed".into())
            } else {
                Ok(())
            }
        }
    }

    struct TrackedOverlay {
        dropped: Rc<Cell<bool>>,
    }
    impl Overlay for TrackedOverlay {
        fn draw(&mut self, _: Drawing) -> Result<(), String> {
            Ok(())
        }
        fn clear_user(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn feedback(&mut self) -> Result<Vec<Feedback>, String> {
            Ok(Vec::new())
        }
    }
    impl Drop for TrackedOverlay {
        fn drop(&mut self) {
            self.dropped.set(true);
        }
    }

    // 1. Guide mode: poll_user throttles layout checks to ~250ms and stops/drops overlay on change.
    let checks = Rc::new(Cell::new(0));
    let broken = Rc::new(Cell::new(false));
    let dropped = Rc::new(Cell::new(false));
    let (client, server) = mem_pair();
    let (mut b, _) = fakes::backends(Some(APP));
    let mut inner = fakes::FakeCapture::new();
    inner.owner = Some(APP);
    inner.windows.push(WindowInfo {
        owner: APP,
        rect: [100.0, 100.0, 800.0, 500.0],
        on_screen: true,
    });
    b.capture = Box::new(LayoutCapture {
        inner,
        checks: checks.clone(),
        broken: broken.clone(),
    });
    let mut cfg = ClientConfig::new("powerdive-windows/0.1");
    cfg.mode = Mode::Guide;
    cfg.scope = CaptureScope::Private {
        binding: APP,
        display: 1,
        name: "fixture".into(),
    };
    let mut c = Client::new(cfg, client, b)
        .with_overlay(Box::new(TrackedOverlay {
            dropped: dropped.clone(),
        }))
        .unwrap();
    let mut brain = Brain(server);
    brain.say(ev::SESSION_CREATED, json!({"session":"s_1","brain":"fixture"}));
    c.start(T).unwrap();
    brain.expect(ev::SESSION_CREATE);

    assert_eq!(c.poll_user().unwrap(), Decision::Ignore);
    assert_eq!(c.poll_user().unwrap(), Decision::Ignore);
    assert_eq!(c.poll_user().unwrap(), Decision::Ignore);
    assert_eq!(checks.get(), 1, "layout check must be throttled within 250ms");
    assert!(!dropped.get());

    broken.set(true);
    std::thread::sleep(Duration::from_millis(260));
    let err = c.poll_user().unwrap_err();
    assert!(err.contains("display layout changed"), "{err}");
    assert!(c.stopped(), "layout failure must stop the session");
    assert!(dropped.get(), "layout failure must tear down overlays immediately");

    // 2. Drive mode with overlay + held key: layout change releases held input AND drops overlay.
    let checks = Rc::new(Cell::new(0));
    let broken = Rc::new(Cell::new(false));
    let dropped = Rc::new(Cell::new(false));
    let (client, server) = mem_pair();
    let (mut b, h) = fakes::backends(Some(APP));
    let mut inner = fakes::FakeCapture::new();
    inner.owner = Some(APP);
    inner.windows.push(WindowInfo {
        owner: APP,
        rect: [100.0, 100.0, 800.0, 500.0],
        on_screen: true,
    });
    b.capture = Box::new(LayoutCapture {
        inner,
        checks: checks.clone(),
        broken: broken.clone(),
    });
    let mut cfg = ClientConfig::new("powerdive-windows/0.1");
    cfg.mode = Mode::Drive;
    cfg.drive_consent = true;
    cfg.scope = CaptureScope::Private {
        binding: APP,
        display: 1,
        name: "fixture".into(),
    };
    let mut c = Client::new(cfg, client, b)
        .with_overlay(Box::new(TrackedOverlay {
            dropped: dropped.clone(),
        }))
        .unwrap();
    let mut brain = Brain(server);
    brain.say(ev::SESSION_CREATED, json!({"session":"s_1","brain":"fixture"}));
    c.start(T).unwrap();
    brain.expect(ev::SESSION_CREATE);
    c.capture_once().unwrap();
    while !brain.idle() {}
    assert_eq!(
        command(&mut brain, &mut c, json!([cmd("c1", "hold shift")]))[0]["ok"],
        true
    );
    assert_eq!(h.held.borrow().names(), ["shift"]);

    broken.set(true);
    let err = c.poll_user().unwrap_err();
    assert!(err.contains("display layout changed"), "{err}");
    assert!(c.stopped());
    assert!(
        h.held.borrow().is_empty(),
        "held Shift must be released on layout change"
    );
    assert!(dropped.get(), "overlay must be dropped on layout change");
}

#[test]
fn takeover_and_double_escape_immediately_drop_overlay_and_release_holds() {
    use powerdive_client_core::draw::{Drawing, Feedback, Overlay};
    use std::{cell::Cell, rc::Rc};

    struct TrackedOverlay {
        dropped: Rc<Cell<bool>>,
        cleared: Rc<Cell<u32>>,
    }
    impl Overlay for TrackedOverlay {
        fn draw(&mut self, _: Drawing) -> Result<(), String> {
            Ok(())
        }
        fn clear_user(&mut self) -> Result<(), String> {
            self.cleared.set(self.cleared.get() + 1);
            Ok(())
        }
        fn feedback(&mut self) -> Result<Vec<Feedback>, String> {
            Ok(Vec::new())
        }
    }
    impl Drop for TrackedOverlay {
        fn drop(&mut self) {
            self.dropped.set(true);
        }
    }

    // 1. Managed Drive takeover via user click: stops, releases hold, drops overlay immediately.
    let dropped = Rc::new(Cell::new(false));
    let cleared = Rc::new(Cell::new(0));
    let (client, server) = mem_pair();
    let (b, h) = fakes::backends(Some(APP));
    let mut cfg = ClientConfig::new("powerdive-windows/0.1");
    cfg.mode = Mode::Drive;
    cfg.drive_consent = true;
    cfg.scope = CaptureScope::Private {
        binding: APP,
        display: 1,
        name: "fixture".into(),
    };
    let mut c = Client::new(cfg, client, b)
        .require_local_prompt()
        .with_overlay(Box::new(TrackedOverlay {
            dropped: dropped.clone(),
            cleared: cleared.clone(),
        }))
        .unwrap();
    let mut brain = Brain(server);
    brain.say(ev::SESSION_CREATED, json!({"session":"s_1","brain":"fixture"}));
    c.start(T).unwrap();
    brain.expect(ev::SESSION_CREATE);
    c.capture_once().unwrap();
    while !brain.idle() {}
    c.send_text("work").unwrap();
    brain.expect(ev::INPUT_TEXT_APPEND);
    assert_eq!(
        command(&mut brain, &mut c, json!([cmd("c1", "hold control")]))[0]["ok"],
        true
    );
    assert_eq!(h.held.borrow().names(), ["control"]);
    assert!(!dropped.get());

    assert_eq!(c.on_user_event(CLICK).unwrap(), Decision::Interrupt);
    assert!(c.stopped());
    assert!(h.held.borrow().is_empty(), "held control must be released on takeover");
    assert!(dropped.get(), "overlay must be dropped immediately on managed takeover");
    let nack = brain.expect(ev::INPUT_NACK);
    assert_eq!(nack["scope"], json!("user-input"));
    assert_eq!(nack["released"], json!(["control"]));

    // 2. Guide double Escape: 1st clears marks, 2nd stops and drops overlay immediately.
    let dropped = Rc::new(Cell::new(false));
    let cleared = Rc::new(Cell::new(0));
    let (client, server) = mem_pair();
    let (b, _) = fakes::backends(Some(APP));
    let mut cfg = ClientConfig::new("powerdive-windows/0.1");
    cfg.mode = Mode::Guide;
    cfg.scope = CaptureScope::Private {
        binding: APP,
        display: 1,
        name: "fixture".into(),
    };
    let mut c = Client::new(cfg, client, b)
        .with_overlay(Box::new(TrackedOverlay {
            dropped: dropped.clone(),
            cleared: cleared.clone(),
        }))
        .unwrap();
    let mut brain = Brain(server);
    brain.say(ev::SESSION_CREATED, json!({"session":"s_1","brain":"fixture"}));
    c.start(T).unwrap();
    brain.expect(ev::SESSION_CREATE);

    assert_eq!(c.on_user_event(esc(1.0)).unwrap(), Decision::Ignore);
    assert_eq!(cleared.get(), 1);
    assert!(!dropped.get());
    assert_eq!(c.on_user_event(esc(1.3)).unwrap(), Decision::KillAll);
    assert!(c.stopped());
    assert!(dropped.get(), "overlay must be dropped immediately on double Escape");
    assert_eq!(brain.expect(ev::INPUT_NACK)["scope"], json!("escape"));
}

#[test]
fn desktop_drive_reuses_scoped_table_and_rejects_same_process_window_switch() {
    use powerdive_client_core::backend::{Accessibility, AxAction, Foreground};
    use std::{cell::Cell, rc::Rc};
    #[derive(Default)]
    struct Desktop {
        hwnd: Cell<isize>,
        reads: Cell<usize>,
        acts: Cell<usize>,
    }
    struct Ax(Rc<Desktop>);
    impl Accessibility for Ax {
        fn supports_foreground(&self) -> bool {
            true
        }
        fn foreground(&self, _: [f64; 4]) -> Option<Foreground> {
            let window = self.0.hwnd.get();
            (window != 0).then_some(Foreground {
                owner: APP,
                window,
                root: window,
                bounds: [0, 0, 800, 500],
            })
        }
        fn tree(&mut self, _: TargetBinding, _: [f64; 4], _: [u32; 2]) -> Result<Vec<AxNode>, String> {
            panic!("desktop must never enumerate sibling windows")
        }
        fn foreground_tree(&mut self, f: Foreground, _: [f64; 4], _: [u32; 2]) -> Result<Vec<AxNode>, String> {
            assert_eq!(f.window, self.0.hwnd.get());
            self.0.reads.set(self.0.reads.get() + 1);
            let mut secure = button("secret", [20, 50, 30, 20], true);
            secure.secure = true;
            Ok(vec![button("Save", [20, 20, 30, 20], true), secure])
        }
        fn act(&mut self, t: TargetBinding, _: &AxElement, _: &AxAction) -> Result<&'static str, String> {
            assert_eq!(t, APP);
            self.0.acts.set(self.0.acts.get() + 1);
            Ok("ax-press")
        }
    }
    let (tx, rx) = mem_pair();
    let (mut backends, _) = fakes::backends(None);
    let desktop = Rc::new(Desktop::default());
    desktop.hwnd.set(10);
    backends.ax = Box::new(Ax(desktop.clone()));
    let mut cfg = ClientConfig::new("powerdive-windows/0.1");
    cfg.mode = Mode::Drive;
    cfg.drive_consent = true;
    let mut brain = Brain(rx);
    brain.say("session.created", json!({"session":"s_1","brain":"powerdive/0.2"}));
    let mut c = Client::new(cfg, tx, backends);
    c.start(T).unwrap();
    assert_eq!(
        brain.expect("session.create")["capabilities"],
        json!(["ax.query", "ax.elements"])
    );
    let capture = |c: &mut Client<MemTransport>, b: &mut Brain| {
        assert!(c.capture_once().unwrap());
        b.expect("media");
        b.expect(ev::FRAME_META);
        b.expect(ev::AX_ELEMENTS)
    };
    let table = capture(&mut c, &mut brain);
    assert_eq!(table["elements"].as_array().unwrap().len(), 1);
    assert_eq!(capture(&mut c, &mut brain)["unchanged"], true);
    let press =
        |id: &str| json!([{"cmd_id":id,"line":"press #1","frame_seq":2,"mode":"drive","element":{"table":"t1","n":1}}]);
    let result = command(&mut brain, &mut c, press("one"));
    assert_eq!(desktop.acts.get(), 1, "{result:?}");
    assert_eq!(desktop.reads.get(), 1);
    desktop.hwnd.set(11);
    assert_eq!(command(&mut brain, &mut c, press("two"))[0]["error"], "stale_target");
    assert_eq!(desktop.acts.get(), 1);
    assert_ne!(capture(&mut c, &mut brain)["table"], "t1");
    desktop.hwnd.set(0);
    assert_eq!(capture(&mut c, &mut brain)["elements"], json!([]));
}
