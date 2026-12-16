use super::*;

fn picker_app(pid: u32) -> App {
    App {
        name: "Example".into(),
        pid,
        start_time: (1u64 << 60) + pid as u64,
    }
}

#[test]
fn scoped_picker_prevents_process_rebinding_and_raw_ids() {
    let mut state = State::default();
    let first = picker_app(22);
    let second = picker_app(33);
    let choices = state.choices(vec![first, second.clone()]).unwrap();
    assert_ne!(choices[0].id, choices[1].id);
    assert!(state.prepare("33", Mode::DryRun, "x".into()).is_err());
    let id = &choices[1].id;
    let review = state.prepare(id, Mode::DryRun, "x".into()).unwrap();
    assert!(review.scope.contains("33"));
    assert!(matches!(&state.pending.as_ref().unwrap().scope, Scope::Private(app) if app == &second));
    let mut restarted = second;
    restarted.start_time += 1;
    state.choices(vec![restarted]).unwrap();
    assert!(state.begin(review.id).is_err());
    assert!(state.prepare(id, Mode::DryRun, "x".into()).is_err());
}

#[test]
fn demo_is_always_offline_and_only_dry_run() {
    let mut state = State::default();
    let app = state.choices(vec![picker_app(22)]).unwrap().remove(0);
    assert!(state.prepare(&app.id, Mode::Background, "x".into()).is_err());
    state.settings = Settings {
        provider: Provider::Openai,
        model: "vision".into(),
    };
    assert!(state.prepare("demo", Mode::Guide, "x".into()).is_err());
    assert!(state.prepare(&app.id, Mode::Drive, "x".into()).is_err());
    assert!(state.prepare(&app.id, Mode::DryRun, " ".into()).is_err());
    assert!(state.prepare(&app.id, Mode::DryRun, "x".repeat(4001)).is_err());
    let private = state.prepare(&app.id, Mode::Background, "x".into()).unwrap();
    assert!(private.disclosure.contains("online provider"));
    assert!(private.disclosure.contains("click and type"));
    let sample = state.prepare("demo", Mode::DryRun, "x".into()).unwrap();
    assert_eq!(sample.provider, "fake:demo");
    assert!(state.begin(private.id).is_err());
}

#[test]
fn authorization_expires_and_is_invalidated_on_cancel_and_settings_change() {
    let mut state = State::default();
    let prepare = |s: &mut State| s.prepare("demo", Mode::DryRun, "x".into()).unwrap().id;
    let id = prepare(&mut state);
    state.pending.as_mut().unwrap().expires = Instant::now();
    assert!(state.begin(id).is_err());
    let id = prepare(&mut state);
    state.stop();
    assert!(state.begin(id).is_err());
    let id = prepare(&mut state);
    state.idle().unwrap();
    assert!(state.begin(id).is_err());
    let id = prepare(&mut state);
    let (_, stop) = state.begin(id).unwrap();
    assert!(state.begin(id).is_err());
    assert!(state.idle().is_err());
    assert!(state.clear().is_err());
    state.stop();
    assert!(stop.load(Ordering::Acquire));
}

#[test]
fn confirmation_rejects_mismatch_expiration_and_wrong_run() {
    let mut state = State::default();
    let review = state.prepare("demo", Mode::DryRun, "x".into()).unwrap();
    state.begin(review.id).unwrap();
    let request = ConfirmRequest {
        confirm_id: "one".into(),
        cmd_id: None,
        summary: "Send".into(),
        countdown_s: 60.0,
    };
    let mut c = Confirmation::new(request.clone()).unwrap();
    assert!(c.matches("one"));
    assert!(!c.matches("two"));
    c.expires = Instant::now();
    assert!(!c.matches("one"));
    state.view.confirmation = Some(Confirmation::new(request.clone()).unwrap());
    assert!(state.confirm(review.id + 1, "one".into(), true).is_err());
    assert!(state.confirm(review.id, "two".into(), true).is_err());
    state.stop();
    assert!(state.view.confirmation.is_none());
    assert!(
        Confirmation::new(ConfirmRequest {
            countdown_s: f64::NAN,
            ..request
        })
        .is_err()
    );
}

#[test]
#[ignore = "set FREEFALL_DESKTOP_PYTHON to an installed debug interpreter"]
fn managed_demo_stop_restart_and_clear() {
    let host = Controller::default();
    for cancel in [true, false, false] {
        let review = host
            .lock()
            .prepare("demo", Mode::DryRun, "Show me a sample dry run.".into())
            .unwrap();
        let (tx, rx) = mpsc::channel();
        host.start(review.id, Arc::new(move |view| tx.send(view).unwrap()))
            .unwrap();
        if cancel {
            host.lock().stop();
        }
        let mut revision = 0;
        loop {
            let next = rx.recv_timeout(Duration::from_secs(20)).unwrap();
            assert!(next.revision > revision);
            revision = next.revision;
            assert!(!next.sharing);
            assert!(next.confirmation.is_none());
            if !next.active {
                assert!(next.error.is_none(), "{:?}", next.error);
                if cancel {
                    assert_eq!(next.status, "Stopped");
                } else {
                    assert_eq!(next.status, "Completed");
                    assert!(!next.replies.is_empty());
                }
                break;
            }
        }
        assert!(host.lock().active.is_none());
        assert!(host.lock().clear().unwrap().review.is_none());
    }
}
