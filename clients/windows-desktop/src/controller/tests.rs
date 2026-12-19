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
    assert!(state.begin(review.id, false).is_err());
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
        ..Settings::default()
    };
    assert!(state.prepare("demo", Mode::Guide, "x".into()).is_err());
    let drive = state.prepare(&app.id, Mode::Drive, "x".into()).unwrap();
    assert!(state.begin(drive.id, false).is_err());
    assert!(state.begin(drive.id, true).is_err());
    assert!(state.prepare(&app.id, Mode::DryRun, " ".into()).is_err());
    assert!(state.prepare(&app.id, Mode::DryRun, "x".repeat(4001)).is_err());
    let private = state.prepare(&app.id, Mode::Background, "x".into()).unwrap();
    assert!(private.disclosure.contains("online provider"));
    assert!(private.disclosure.contains("click and type"));
    let sample = state.prepare("demo", Mode::DryRun, "x".into()).unwrap();
    assert_eq!(sample.provider, "fake:demo");
    assert!(state.begin(private.id, false).is_err());
}

#[test]
fn drive_is_explicit_and_scoped_to_the_reviewed_process() {
    let mut state = State::default();
    let app = state.choices(vec![picker_app(51)]).unwrap().remove(0);
    assert!(state.prepare(&app.id, Mode::Drive, "x".into()).is_err());
    state.settings.provider = Provider::Ollama;
    state.settings.model = "vision".into();
    let guide = state.prepare(&app.id, Mode::Guide, "x".into()).unwrap();
    assert!(state.begin(guide.id, true).is_err());
    let drive = state.prepare(&app.id, Mode::Drive, "x".into()).unwrap();
    assert!(drive.disclosure.contains("15 seconds"));
    assert!(state.pending.as_ref().unwrap().drive_consent.is_none());
    let (request, _) = state.begin(drive.id, true).unwrap();
    assert!(request.drive_consent.is_some());
    assert!(matches!(request.scope, Scope::Private(app) if app.pid == 51));
    state.stop();
    assert!(state.begin(drive.id, true).is_err());
    assert!(state.drawings(drive.id, Some(true)).is_err());
}

#[test]
fn routine_requires_the_exact_target_and_a_fresh_review() {
    let mut state = State::default();
    let id = state.choices(vec![picker_app(51)]).unwrap().remove(0).id;
    let routine = |target| {
        Some(Routine {
            name: "Weekly".into(),
            plan: json!({"target":target,"request":"Search","steps":[{"action":"plan"}]}),
        })
    };
    let text = "Run Weekly";
    assert!(
        state
            .review(&id, Mode::DryRun, text.into(), routine("Example"))
            .is_err()
    );
    state.settings.provider = Provider::Chatgpt;
    state.settings.model = "default".into();
    assert!(
        state
            .review(&id, Mode::Background, text.into(), routine("Other"))
            .is_err()
    );
    assert!(state.review(&id, Mode::Guide, text.into(), routine("Example")).is_err());
    assert!(
        state
            .review(&id, Mode::DryRun, "Run Wrong".into(), routine("Example"))
            .is_err()
    );
    let review = state
        .review(&id, Mode::Background, text.into(), routine("Example"))
        .unwrap();
    assert!(review.disclosure.contains("ChatGPT"));
    assert!(review.disclosure.contains("planner may take over"));
    state.choices(vec![picker_app(51)]).unwrap();
    assert!(state.begin(review.id, false).is_err());
    assert!(state.candidate(review.id).is_err());
}

#[test]
fn private_context_requires_settings_and_is_never_sent_to_the_sample() {
    let mut state = State::default();
    let id = state.choices(vec![picker_app(51)]).unwrap().remove(0).id;
    let private = state.prepare(&id, Mode::DryRun, "text".into()).unwrap();
    assert!(!private.disclosure.contains("local history"));
    state.settings.privacy = crate::settings::Privacy {
        history: true,
        notes: true,
        memory: true,
        recent: true,
    };
    let private = state.prepare(&id, Mode::DryRun, "text".into()).unwrap();
    for part in [
        "Notes for this app",
        "12 recent requests",
        "saved preferences",
        "local history",
    ] {
        assert!(private.disclosure.contains(part));
    }
    let sample = state.prepare("demo", Mode::DryRun, "text".into()).unwrap();
    assert!(sample.disclosure.contains("local history"));
    let prefs = &state.pending.as_ref().unwrap().settings.privacy;
    assert!(prefs.history && !prefs.memory && !prefs.notes && !prefs.recent);
    state.library_busy = true;
    assert!(state.begin(sample.id, false).is_err());
}

#[test]
fn authorization_expires_and_is_invalidated_on_cancel_and_settings_change() {
    let mut state = State::default();
    let prepare = |s: &mut State| s.prepare("demo", Mode::DryRun, "x".into()).unwrap().id;
    let id = prepare(&mut state);
    state.pending.as_mut().unwrap().expires = Instant::now();
    assert!(state.begin(id, false).is_err());
    let id = prepare(&mut state);
    state.stop();
    assert!(state.begin(id, false).is_err());
    let id = prepare(&mut state);
    state.idle().unwrap();
    assert!(state.begin(id, false).is_err());
    let id = prepare(&mut state);
    let (_, stop) = state.begin(id, false).unwrap();
    assert!(state.begin(id, false).is_err());
    assert!(state.idle().is_err());
    assert!(state.clear().is_err());
    state.stop();
    assert!(stop.load(Ordering::Acquire));
}

#[test]
fn confirmation_rejects_mismatch_expiration_and_wrong_run() {
    let mut state = State::default();
    let review = state.prepare("demo", Mode::DryRun, "x".into()).unwrap();
    state.begin(review.id, false).unwrap();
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
#[ignore = "set POWERDIVE_DESKTOP_PYTHON to an installed debug interpreter"]
fn managed_demo_stop_restart_and_clear() {
    let host = Controller::default();
    for cancel in [true, false, false] {
        let review = host
            .lock()
            .prepare("demo", Mode::DryRun, "Show me a sample dry run.".into())
            .unwrap();
        let (tx, rx) = mpsc::channel();
        host.start(review.id, false, Arc::new(move |view| tx.send(view).unwrap()))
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

#[test]
fn desktop_consent_is_bound_to_live_microphone_session() {
    let mut state = State::default();
    state.settings.provider = Provider::Chatgpt;
    state.settings.model = "gpt-6-luna".into();
    let session = Arc::new(AtomicBool::new(false));
    assert!(state.utterance(&session, "hello".into()).is_err());
    state.listening = Some(session.clone());
    assert!(state.utterance(&Arc::default(), "hello".into()).is_err());
    assert!(state.prepare("demo", Mode::DryRun, "hello".into()).is_err());
    let id = state.utterance(&session, "hello".into()).unwrap();
    session.store(true, Ordering::Release);
    assert!(state.begin(id, true).is_err());
    assert!(state.utterance(&session, "hello".into()).is_err());
}

#[test]
fn typed_desktop_needs_explicit_review_and_no_microphone() {
    let mut state = State::default();
    state.settings.provider = Provider::Chatgpt;
    state.settings.model = "gpt-6-luna".into();
    let review = state
        .prepare("primary-desktop", Mode::Drive, "describe this chart".into())
        .unwrap();
    assert!(review.disclosure.contains("entire primary display"));
    assert!(state.begin(review.id, false).is_err());
    let review = state
        .prepare("primary-desktop", Mode::Drive, "describe this chart".into())
        .unwrap();
    let (request, _) = state.begin(review.id, true).unwrap();
    assert!(request.drive_consent.is_some());
    assert!(state.listening.is_none());
}

#[test]
fn guidance_never_grants_drive() {
    let mut state = State::default();
    state.settings.provider = Provider::Chatgpt;
    state.settings.model = "gpt-6-luna".into();
    let id = Arc::new(AtomicBool::new(false));
    state.listening = Some(id.clone());
    let app = desktop::App {
        name: "Editor".into(),
        pid: 42,
        start_time: 7,
    };
    let review = state
        .spoken_task(&id, "Show me where to save".into(), Some(app.clone()))
        .unwrap();
    let (r, _) = state.begin(review, false).unwrap();
    assert!(matches!(r.scope,Scope::Private(a) if a==app));
    assert_eq!(r.review.mode, Mode::Guide);
    assert!(r.drive_consent.is_none());
}

#[test]
fn desktop_restrictions_are_bound_to_reviewed_picker_ids() {
    let mut state = State::default();
    state.settings.provider = Provider::Chatgpt;
    state.settings.model = "gpt-6-luna".into();
    let choices = state.choices(vec![picker_app(17), picker_app(18)]).unwrap();
    let ids: Vec<_> = choices.into_iter().map(|c| c.id).collect();
    let review = state
        .restricted_task("primary-desktop", "Move a file".into(), ids.clone())
        .unwrap();
    assert!(review.disclosure.contains("PID 17") && review.disclosure.contains("PID 18"));
    state.choices(vec![picker_app(17)]).unwrap();
    assert!(state.begin(review.id, true).is_err());
    assert!(state.restricted_task("primary-desktop", "a".into(), ids).is_err());
    assert!(state.prepare("desktop:0", Mode::Drive, "a".into()).is_err());
}
