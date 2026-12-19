//! End to end on a real Windows desktop (the windows-latest runner): the real
//! backends against the Win32 fixture app and the real brain with a scripted
//! fake model. Private mode, background mode: the client reads the fixture's
//! UI Automation tree, the scripted planner types into the Name field and
//! presses the button by element number, and the fixture reports the press.
//! Also: a full-screen frame, and the hooks seeing Esc twice.
//!
//! These inject input and capture the screen, so they only run when
//! POWERDIVE_WINDOWS_E2E=1 (CI sets it). Once opted in, the brain test requires
//! POWERDIVE_PYTHON to point at a Python with the brain installed.
#![cfg(windows)]

use std::cell::RefCell;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use powerdive_client_core::backend::{Accessibility, AxAction, Capture, Frame};
use powerdive_client_core::privacy::{self, AxNode, CapturePlan, CaptureScope, TargetBinding, WindowInfo};
use powerdive_client_core::protocol::{AxElement, BrainEvent, DisplayInfo, Mode};
use powerdive_client_core::safety::{Decision, InputArbiter};
use powerdive_client_core::transport::WsTransport;
use powerdive_client_core::{Client, ClientConfig};
use powerdive_windows::{CLIENT_NAME, win};

const SECRET: &str = "fixture-secret-7f3a";

fn enabled() -> bool {
    if std::env::var("POWERDIVE_WINDOWS_E2E").as_deref() != Ok("1") {
        eprintln!("skipped: set POWERDIVE_WINDOWS_E2E=1 on a Windows desktop you can give to the test");
        return false;
    }
    true
}

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

struct Proc(Child);

impl Drop for Proc {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn lines(child: &mut Child) -> Receiver<String> {
    let (tx, rx) = channel();
    let out = child.stdout.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

/// The real brain with the scripted fake model, reading its replies from `script`.
fn brain(script: &PathBuf) -> (Proc, String) {
    let python = std::env::var("POWERDIVE_PYTHON")
        .expect("POWERDIVE_WINDOWS_E2E=1 requires POWERDIVE_PYTHON with the brain installed");
    let root = repo();
    let data = root.join(".scratch").join("fake-brain-windows");
    std::fs::create_dir_all(&data).unwrap();
    let mut child = Command::new(python)
        .arg(root.join("clients").join("scripts").join("fake_brain.py"))
        .args(["--provider", "fake:scripted", "--data-dir"])
        .arg(&data)
        .current_dir(&root)
        .env("POWERDIVE_FAKE_SCRIPT_FILE", script)
        .env_remove("OPENAI_API_KEY")
        .env_remove("ANTHROPIC_API_KEY")
        .env_remove("GEMINI_API_KEY")
        .env_remove("OPENROUTER_API_KEY")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start the fake brain");
    let rx = lines(&mut child);
    let line = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("fake brain printed no port");
    let port = line
        .trim()
        .strip_prefix("PORT ")
        .unwrap_or_else(|| panic!("fake brain said {line:?}"))
        .to_string();
    (Proc(child), format!("ws://127.0.0.1:{port}/v1/session"))
}

struct Fixture {
    _proc: Proc,
    pid: u32,
    out: Receiver<String>,
}

fn fixture() -> Fixture {
    marked_fixture(&[])
}

fn marked_fixture(args: &[&str]) -> Fixture {
    let mut child = Command::new(env!("CARGO_BIN_EXE_powerdive-fixture"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start the fixture");
    let out = lines(&mut child);
    let ready = out.recv_timeout(Duration::from_secs(10)).expect("fixture not ready");
    let pid = ready
        .strip_prefix("ready pid=")
        .and_then(|p| p.parse().ok())
        .unwrap_or_else(|| panic!("{ready:?}"));
    Fixture {
        _proc: Proc(child),
        pid,
        out,
    }
}

/// Records every tree the real backend returns.
struct RecordingAx {
    inner: Box<dyn Accessibility>,
    trees: Rc<RefCell<Vec<Vec<AxNode>>>>,
    reads: Rc<RefCell<Vec<TargetBinding>>>,
}

impl Accessibility for RecordingAx {
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.reads.borrow_mut().push(target);
        let t = self.inner.tree(target, region, frame)?;
        self.trees.borrow_mut().push(t.clone());
        Ok(t)
    }
    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        self.inner.act(target, element, action)
    }
}

/// Owner, width and height of one captured frame.
type FrameRecord = (Option<TargetBinding>, u32, u32);

/// Records the owner and size of every frame.
struct RecordingCapture {
    inner: Box<dyn Capture>,
    frames: Rc<RefCell<Vec<FrameRecord>>>,
}

impl Capture for RecordingCapture {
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
        let f = self.inner.grab(display, plan)?;
        assert_eq!(&f.jpeg[..2], &[0xFF, 0xD8], "a JPEG");
        self.frames.borrow_mut().push((f.owner, f.width, f.height));
        Ok(f)
    }
}

fn values(nodes: &[AxNode], out: &mut Vec<String>) {
    for n in nodes {
        out.extend(n.value.clone());
        out.extend(n.title.clone());
        out.extend(n.label.clone());
        values(&n.children, out);
    }
}

#[test]
fn private_background_session_types_and_presses_through_ui_automation() {
    if !enabled() {
        return;
    }
    let script = repo().join(".scratch").join("windows-e2e-script.txt");
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    std::fs::write(&script, "done \"nothing yet\"\n").unwrap();
    let (_brain, url) = brain(&script);
    let _com = win::init().unwrap();
    let fx = fixture();

    let deadline = Instant::now() + Duration::from_secs(10);
    let target = loop {
        match win::find_target("powerdive-fixture") {
            Ok(t) => break t,
            Err(e) if Instant::now() > deadline => panic!("{e}"),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    assert_eq!(target.pid, fx.pid);

    let mut b = win::backends(Some(target)).unwrap();
    let trees = Rc::new(RefCell::new(Vec::new()));
    let reads = Rc::new(RefCell::new(Vec::new()));
    let frames = Rc::new(RefCell::new(Vec::new()));
    b.ax = Box::new(RecordingAx {
        inner: b.ax,
        trees: trees.clone(),
        reads: reads.clone(),
    });
    b.capture = Box::new(RecordingCapture {
        inner: b.capture,
        frames: frames.clone(),
    });

    let mut cfg = ClientConfig::new(CLIENT_NAME);
    cfg.mode = Mode::Background;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: target,
        name: "powerdive-fixture".into(),
    };
    assert_eq!(cfg.platform.as_deref(), Some("windows"));
    let t = WsTransport::connect(&url, Duration::from_secs(5)).unwrap();
    let mut c = Client::new(cfg, t, b);
    c.start(Duration::from_secs(10)).unwrap();
    assert!(c.capture_once().unwrap(), "first Private-mode frame: {:?}", c.log);

    // Number the elements exactly as the client did, then script the planner.
    let (owner, w, h) = *frames.borrow().last().unwrap();
    assert_eq!(owner, Some(target), "Private-mode frames come from the target only");
    let tree = trees.borrow().last().unwrap().clone();
    let (table, _) = privacy::element_table(&tree, target, [w, h]);
    let field = table
        .iter()
        .find(|e| e.role == "field")
        .unwrap_or_else(|| panic!("no field in {table:?}"));
    let button = table
        .iter()
        .find(|e| e.title.as_deref() == Some("Press me"))
        .unwrap_or_else(|| panic!("no button in {table:?}"));
    assert_eq!(
        table.iter().filter(|e| e.role == "field").count(),
        1,
        "the password field is never listed: {table:?}"
    );
    std::fs::write(
        &script,
        format!(
            "type #{} \"hello from powerdive\"\npress #{}\ndone \"typed and pressed\"\n",
            field.n.unwrap(),
            button.n.unwrap()
        ),
    )
    .unwrap();

    c.send_text("fill in the name and press the button").unwrap();
    let deadline = Instant::now() + Duration::from_secs(40);
    let mut last = Instant::now();
    loop {
        assert!(
            Instant::now() < deadline,
            "task did not finish: {:?} {:?}",
            c.results,
            c.log
        );
        if let Some(BrainEvent::TaskUpdated(t)) = c.pump(Duration::from_millis(100)).unwrap()
            && t.state == "done"
        {
            break;
        }
        if last.elapsed() > Duration::from_millis(500) {
            c.capture_once().unwrap();
            last = Instant::now();
        }
    }
    let via: Vec<String> = c
        .results
        .iter()
        .map(|r| r.observed.as_ref().map(|o| o["via"].to_string()).unwrap_or_default())
        .collect();
    assert!(c.results.iter().all(|r| r.ok), "{:?}", c.results);
    assert!(via.iter().any(|v| v.contains("ax-value")), "{via:?}");
    assert!(via.iter().any(|v| v.contains("ax-press")), "{via:?}");
    let pressed = fx
        .out
        .recv_timeout(Duration::from_secs(5))
        .expect("the fixture saw no press");
    assert_eq!(pressed, "pressed name=hello from powerdive");

    // Privacy: the secret never left the client, nothing else was read.
    let mut seen = Vec::new();
    for t in trees.borrow().iter() {
        values(t, &mut seen);
    }
    assert!(
        !seen.iter().any(|v| v.contains(SECRET)),
        "the password field was read: {seen:?}"
    );
    assert!(reads.borrow().iter().all(|r| *r == target));
    assert!(frames.borrow().iter().all(|(o, _, _)| *o == Some(target)));
}

#[test]
fn private_pixels_stay_with_the_selected_instance_under_occlusion_and_exit() {
    if !enabled() {
        return;
    }
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::WindowFromPoint;

    let _com = win::init().unwrap();
    let selected = marked_fixture(&["--green"]);
    let binding = TargetBinding {
        pid: selected.pid,
        start_time: win::probe::start_time(selected.pid).unwrap(),
    };
    let mut b = win::backends(Some(binding)).unwrap();
    let scope = CaptureScope::Private {
        display: 1,
        binding,
        name: "powerdive-fixture".into(),
    };
    let bounds = b.capture.display_bounds(1).unwrap();
    let plan = privacy::plan_capture(&scope, bounds, &b.capture.windows()).unwrap();
    let [left, top, width, height] = plan.keep.as_ref().unwrap()[0];
    // Blank area well inside the window, away from the form and title.
    let point = POINT {
        x: (left + width * 0.75) as i32,
        y: (top + height * 0.83) as i32,
    };
    let first = b.capture.grab(1, &plan).unwrap();
    assert_green(&first);
    let cover = marked_fixture(&["--magenta"]);
    // SAFETY: a read-only hit test. Prove the foreign instance actually covers the pixel.
    let hit = unsafe { WindowFromPoint(point) };
    assert_eq!(win::probe::pid_of(hit), cover.pid, "occlusion precondition failed");
    let second = b.capture.grab(1, &plan).unwrap();
    assert_eq!(second.owner, Some(binding));
    assert_green(&second);
    drop(selected);
    assert_eq!(win::probe::start_time(binding.pid), None);
    assert!(
        b.capture.grab(1, &plan).is_err(),
        "no cached frame or same-name fallback"
    );
    assert!(privacy::plan_capture(&scope, bounds, &b.capture.windows()).is_err());
}

fn assert_green(frame: &Frame) {
    use windows::Win32::Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat24bppBGR, IWICImagingFactory, WICConvertBitmapSource,
        WICDecodeMetadataCacheOnLoad,
    };
    use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
    // SAFETY: COM was initialized above. The JPEG buffer lives longer than
    // the stream, and the output buffer spans the entire decoded image.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).unwrap();
        let stream = factory.CreateStream().unwrap();
        stream.InitializeFromMemory(&frame.jpeg).unwrap();
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .unwrap();
        let source = WICConvertBitmapSource(&GUID_WICPixelFormat24bppBGR, &decoder.GetFrame(0).unwrap()).unwrap();
        let (mut width, mut height) = (0, 0);
        source.GetSize(&mut width, &mut height).unwrap();
        assert_eq!((width, height), (frame.width, frame.height));
        let stride = 3 * width;
        let mut pixels = vec![0; (stride * height) as usize];
        source.CopyPixels(std::ptr::null(), stride, &mut pixels).unwrap();
        let offset = ((height * 83 / 100) * stride + width * 3 / 4 * 3) as usize;
        let pixel = &pixels[offset..offset + 3];
        assert!(
            pixel[1] > 160 && pixel[0] < 90 && pixel[2] < 90,
            "wrong private marker: {pixel:?}"
        );
        assert!(pixels[..3].iter().all(|&v| v < 45), "private padding must be black");
    }
}

#[test]
fn full_screen_capture_sends_the_primary_display() {
    if !enabled() {
        return;
    }
    // Each step is logged first, so a crash in native code names its call.
    eprintln!("capture e2e: backends");
    let _com = win::init().unwrap();
    let mut b = win::backends(None).unwrap();
    let bounds = b.capture.display_bounds(1).unwrap();
    eprintln!("capture e2e: display 1 is {bounds:?}, grabbing");
    let plan = privacy::plan_capture(&CaptureScope::FullScreen { display: 1 }, bounds, &[]).unwrap();
    let f = b.capture.grab(1, &plan).unwrap();
    eprintln!("capture e2e: frame {}x{}", f.width, f.height);
    assert_eq!(&f.jpeg[..2], &[0xFF, 0xD8]);
    assert_eq!(f.owner, None);
    assert!(f.width as f64 <= bounds[2] && f.width <= 1920 && f.height > 0);
}

fn esc(extra: usize) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VK_ESCAPE,
    };
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_ESCAPE,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: extra,
            },
        },
    };
    let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
    // SAFETY: two initialized keyboard records.
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    std::thread::sleep(Duration::from_millis(50));
}

#[test]
fn the_hooks_see_the_users_escape_twice_and_ignore_the_agents() {
    if !enabled() {
        return;
    }
    let monitor = win::monitor::Monitor::start().unwrap();
    // The agent's own Esc (tagged) twice: ignored.
    esc(powerdive_windows::keys::EXTRA_INFO);
    esc(powerdive_windows::keys::EXTRA_INFO);
    std::thread::sleep(Duration::from_millis(200));
    let mut a = InputArbiter::new();
    let decisions: Vec<Decision> = monitor.drain().into_iter().map(|e| a.observe(e, true)).collect();
    assert!(!decisions.is_empty(), "the hooks saw nothing");
    assert!(decisions.iter().all(|d| *d == Decision::Ignore), "{decisions:?}");
    // The same keys untagged (as if the user pressed them): Esc twice stops everything.
    esc(0);
    esc(0);
    std::thread::sleep(Duration::from_millis(200));
    let decisions: Vec<Decision> = monitor.drain().into_iter().map(|e| a.observe(e, true)).collect();
    assert!(decisions.contains(&Decision::KillAll), "{decisions:?}");
}

/// Drive mode is not reachable from the binary yet (runner.rs refuses it);
/// this drives the real input backend directly on the runner's desktop.
#[test]
fn drive_holds_are_tracked_released_and_kept_on_the_target() {
    if !enabled() {
        return;
    }
    use powerdive_client_core::plan::PlannedEvent;
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    let _com = win::init().unwrap();
    let fx = fixture();
    let deadline = Instant::now() + Duration::from_secs(10);
    let target = loop {
        match win::find_target("powerdive-fixture") {
            Ok(t) => break t,
            Err(e) if Instant::now() > deadline => panic!("{e}"),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    assert_eq!(target.pid, fx.pid);
    let mut b = win::backends(Some(target)).unwrap();
    // SAFETY: reads key state only.
    let lshift_down = || unsafe { GetAsyncKeyState(0xA0) } < 0;

    // Full screen drive: hold shift, then a second post is not blocked by
    // the agent's own shift (the modifier guard leaves it out).
    let hold = [PlannedEvent::KeyDown { key: "shift".into() }];
    assert_eq!(b.input.post(&hold, Mode::Drive, None).unwrap(), "hid-events");
    assert!(lshift_down());
    assert_eq!(b.input.held(), ["shift"]);
    assert!(
        b.input
            .post(&[PlannedEvent::Sleep { ms: 1 }], Mode::Drive, None)
            .is_ok(),
        "own hold is not the user's"
    );
    // Esc twice, takeover and exit all go through release_all.
    assert_eq!(b.input.release_all().unwrap(), ["shift"]);
    assert!(!lshift_down(), "shift is up again");
    assert!(b.input.held().is_empty());

    // Private mode drive: a point far outside the fixture's window is refused
    // before anything is sent (the fixture sits at 120,120, 440x200).
    let away = [
        PlannedEvent::MouseMove { x: 5.0, y: 5.0 },
        PlannedEvent::MouseDown {
            button: powerdive_client_core::lines::Button::Left,
        },
    ];
    assert!(
        b.input
            .post(&away, Mode::Drive, Some(target))
            .unwrap_err()
            .contains("off_target_window")
    );
    assert!(b.input.held().is_empty(), "nothing went down");
}

use powerdive_client_core::transport::{Incoming, MemTransport, Transport, mem_pair};
use powerdive_windows::desktop::{self, Config, DriveConsent, Event, Options, Scope, Session};

const TIMEOUT: Duration = Duration::from_secs(20);

struct Desktop {
    session: Session,
    brain: MemTransport,
    events: Receiver<Event>,
}

impl Desktop {
    fn start(fixture: &Fixture, mode: Mode, overlays: bool) -> Self {
        let app = desktop::apps().into_iter().find(|a| a.pid == fixture.pid).unwrap();
        let options = Options {
            drive_consent: (mode == Mode::Drive).then(|| DriveConsent::for_app(app.clone())),
            overlays,
            companion: overlays,
        };
        let config = Config {
            brain: String::new(),
            mode,
            scope: Scope::Private(app),
        };
        let (client, brain) = mem_pair();
        let (tx, events) = channel();
        let session = desktop::start_with_options(config, client, options, move |e| {
            let _ = tx.send(e);
        })
        .unwrap();
        let mut d = Self { session, brain, events };
        let create = d.receive("session.create");
        assert_eq!(
            create.contains(r#""drive_consent":true"#),
            mode == Mode::Drive,
            "{create}"
        );
        assert_eq!(create.contains(r#""draw""#), overlays, "{create}");
        assert!(!create.contains("draw.visible"));
        d.say("session.created", r#"{"session":"s","brain":"fixture"}"#);
        let ready = d.events.recv_timeout(TIMEOUT).unwrap();
        assert!(matches!(ready, Event::Ready(_)), "{ready:?}");
        d.session.prompt("fixture".into()).unwrap();
        d.receive("input.text.append");
        d.say(
            "task.updated",
            r#"{"task_id":1,"title":"fixture","state":"active","origin":"user"}"#,
        );
        d
    }

    fn receive(&mut self, kind: &str) -> String {
        let until = Instant::now() + TIMEOUT;
        while Instant::now() < until {
            match self
                .brain
                .recv(until.saturating_duration_since(Instant::now()))
                .unwrap()
            {
                Some(Incoming::Text(t)) if t.contains(kind) => return t,
                Some(Incoming::Closed) | None => break,
                _ => {}
            }
        }
        panic!(
            "missing {kind}, events: {:?}",
            self.events.try_iter().collect::<Vec<_>>()
        );
    }

    fn say(&mut self, kind: &str, data: &str) {
        self.brain
            .send_text(format!(r#"{{"type":"{kind}","session":"s","data":{data}}}"#))
            .unwrap();
    }

    fn command(&mut self, line: &str) -> String {
        self.say(
            "computer.commands",
            &format!(r#"{{"cmds":[{{"cmd_id":"c","frame_seq":1,"line":"{line}"}}]}}"#),
        );
        self.receive("computer.command.results")
    }
}

fn fixture_window(fx: &Fixture) -> windows::Win32::Foundation::HWND {
    let hwnd = win::probe::windows()
        .into_iter()
        .find(|(_, w)| w.on_screen && w.owner.pid == fx.pid)
        .unwrap()
        .0;
    win::probe::hwnd(hwnd)
}

fn focus(fx: &Fixture) {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SetForegroundWindow};
    let hwnd = fixture_window(fx);
    // SAFETY: only the opt-in hosted fixture process is activated.
    unsafe {
        let _ = SetForegroundWindow(hwnd);
        let end = Instant::now() + Duration::from_secs(2);
        while GetForegroundWindow() != hwnd && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert_eq!(GetForegroundWindow(), hwnd, "fixture needs an interactive desktop");
    }
}

#[test]
fn desktop_drive_releases_a_held_modifier_on_stop_and_brain_disconnect() {
    if !enabled() {
        return;
    }
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    let _com = win::init().unwrap();
    let fx = fixture();
    // SAFETY: read the left Shift state on the hosted runner only.
    let down = || unsafe { GetAsyncKeyState(0xA0) } < 0;
    for disconnect in [false, true] {
        focus(&fx);
        let mut d = Desktop::start(&fx, Mode::Drive, false);
        assert!(!down());
        let result = d.command("hold shift");
        assert!(result.contains("hid-events") && down(), "{result}");
        d.say(
            "computer.commands",
            r#"{"cmds":[{"cmd_id":"w","frame_seq":1,"line":"wait 10000"}]}"#,
        );
        std::thread::sleep(Duration::from_millis(80));
        let start = Instant::now();
        if disconnect {
            drop(d.brain);
            assert!(d.session.join().is_err());
        } else {
            d.session.stop();
            d.session.join().unwrap();
        }
        assert!(!down(), "Shift was left down");
        assert!(start.elapsed() < Duration::from_secs(3), "wait blocked stop");
    }
}

#[test]
fn desktop_drive_releases_before_confirmation_and_stops_on_focus_loss() {
    if !enabled() {
        return;
    }
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    let _com = win::init().unwrap();
    let fx = fixture();
    focus(&fx);
    let mut d = Desktop::start(&fx, Mode::Drive, false);
    assert!(d.command("hold shift").contains("hid-events"));
    d.say(
        "confirm.request",
        r#"{"confirm_id":"review","summary":"fixture","countdown_s":20}"#,
    );
    loop {
        match d.events.recv_timeout(TIMEOUT).unwrap() {
            Event::Confirm(_) => break,
            Event::Error(e) => panic!("{e}"),
            _ => {}
        }
    }
    // SAFETY: read-only query while the separate confirmation UI may take focus.
    assert!(unsafe { GetAsyncKeyState(0xA0) } >= 0);
    let other = fixture();
    focus(&other);
    d.session.confirm("review".into(), true).unwrap();
    std::thread::sleep(Duration::from_millis(120));
    assert!(!d.session.is_finished());
    focus(&fx);
    assert!(d.receive("confirm.reply").contains(r#""approved":true"#));
    assert!(d.command("hold shift").contains("hid-events"));
    focus(&other);
    let end = Instant::now() + Duration::from_secs(4);
    while !d.session.is_finished() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(d.session.is_finished(), "lost focus should stop drive");
    let _ = d.session.join();
    // SAFETY: no Shift hold may survive a foreground change.
    assert!(unsafe { GetAsyncKeyState(0xA0) } >= 0);
}

fn guide_hwnd() -> Option<windows::Win32::Foundation::HWND> {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, IsWindowVisible};
    use windows::core::w;
    // SAFETY: read-only search for this test process's native guide class.
    unsafe {
        FindWindowW(w!("Powerdive.Guide.v1"), None)
            .ok()
            .filter(|h| win::probe::pid_of(*h) == std::process::id() && IsWindowVisible(*h).as_bool())
    }
}

fn above(upper: windows::Win32::Foundation::HWND, lower: windows::Win32::Foundation::HWND) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GW_HWNDNEXT, GetWindow};
    let mut cur = upper;
    for _ in 0..2000 {
        // SAFETY: read-only z-order walk.
        let Ok(next) = (unsafe { GetWindow(cur, GW_HWNDNEXT) }) else {
            return false;
        };
        if next.0.is_null() {
            return false;
        }
        if next == lower {
            return true;
        }
        cur = next;
    }
    false
}

#[test]
fn guide_is_click_through_excluded_from_capture_and_bound_to_one_app() {
    if !enabled() {
        return;
    }
    use windows::Win32::Foundation::{POINT, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_EXSTYLE, GetForegroundWindow, GetWindowDisplayAffinity, GetWindowLongPtrW, GetWindowRect,
        WDA_EXCLUDEFROMCAPTURE, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WindowFromPoint,
    };
    let _com = win::init().unwrap();
    let fx = marked_fixture(&["--green"]);
    focus(&fx);
    let target = fixture_window(&fx);
    let binding = TargetBinding {
        pid: fx.pid,
        start_time: win::probe::start_time(fx.pid).unwrap(),
    };
    let mut d = Desktop::start(&fx, Mode::Guide, true);
    let result = d.command("line 290 179 390 179 red width=22 @test keep");
    assert!(result.contains(r#""via":"overlay""#), "{result}");
    let overlay = guide_hwnd().expect("native overlay was not shown");
    // SAFETY: all probes are read-only. The marker lies on the fixture at
    // frame (342,179) with eight pixels of private padding.
    unsafe {
        let mut affinity = 0;
        GetWindowDisplayAffinity(overlay, &mut affinity).unwrap();
        assert_eq!(affinity, WDA_EXCLUDEFROMCAPTURE.0);
        let style = GetWindowLongPtrW(overlay, GWL_EXSTYLE) as u32;
        let expected = (WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT).0;
        assert_eq!(style & expected, expected);
        let mut r = RECT::default();
        GetWindowRect(overlay, &mut r).unwrap();
        assert_eq!([r.left, r.top, r.right, r.bottom], [120, 120, 560, 320]);
        assert_eq!(GetForegroundWindow(), target, "guide took focus");
        assert_eq!(
            win::probe::pid_of(WindowFromPoint(POINT { x: 454, y: 291 })),
            fx.pid,
            "guide intercepted a hit"
        );
    }
    // The helper decodes pixels at the exact location of the thick red line.
    let mut b = win::backends(Some(binding)).unwrap();
    let scope = CaptureScope::Private {
        display: 1,
        binding,
        name: "powerdive-fixture".into(),
    };
    let plan = privacy::plan_capture(&scope, b.capture.display_bounds(1).unwrap(), &b.capture.windows()).unwrap();
    assert_green(&b.capture.grab(1, &plan).unwrap());
    let result = d.command("point 210 70");
    assert!(result.contains("draw_secure_field"), "{result}");
    let result = d.command("point 2 2");
    assert!(result.contains("off_target_window"), "{result}");
    let result = d.command("click 160 136");
    assert!(result.contains("guide mode never acts"), "{result}");
    assert!(fx.out.try_recv().is_err());
    let other = marked_fixture(&["--magenta"]);
    let other_hwnd = fixture_window(&other);
    focus(&other);
    std::thread::sleep(Duration::from_millis(150));
    // SAFETY: the unrelated instance must occlude this private guide.
    assert_eq!(
        win::probe::pid_of(unsafe { WindowFromPoint(POINT { x: 454, y: 291 }) }),
        other.pid
    );
    assert!(
        above(other_hwnd, overlay),
        "unrelated foreground window must sit above overlay"
    );
    assert!(
        above(overlay, target),
        "overlay must stay immediately above its target while occluded"
    );
    focus(&fx);
    let end = Instant::now() + Duration::from_secs(2);
    while !(above(overlay, target) && above(overlay, other_hwnd)) && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        above(overlay, target) && above(overlay, other_hwnd),
        "overlay must return above target and other after refocus"
    );
    d.session.stop();
    d.session.join().unwrap();
    assert!(guide_hwnd().is_none(), "overlay survived stop");
}

#[test]
fn guide_renders_cards_ink_and_elements_and_follows_the_target() {
    if !enabled() {
        return;
    }
    use windows::Win32::Foundation::RECT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    };
    let _com = win::init().unwrap();
    let fx = fixture();
    focus(&fx);
    let target = fixture_window(&fx);
    let mut d = Desktop::start(&fx, Mode::Guide, true);
    for line in [
        "box 106 116 145 41 green @btn keep",
        "step 1 91 132 'Press' yellow",
        "point 157 136 'Here'",
        "arrow 302 151 247 135 'Save' orange",
        "marker 275 165 30 5 25 -5 width=12 speed=fast",
        "stroke 274 143 289 136 301 150",
        "answer 246 136 '[Help](https://invalid/) is here'",
    ] {
        let result = d.command(line);
        assert!(result.contains(r#""via":"overlay""#), "{line}: {result}");
    }
    // The Name edit is first in the fixture's controls, the password
    // edit is filtered. Element marks are resolved against the named table.
    d.say(
        "computer.commands",
        r#"{"cmds":[{"cmd_id":"el","line":"box #1 @name keep","element":{"table":"t1","n":1},"frame_seq":1}]}"#,
    );
    let result = d.receive("computer.command.results");
    assert!(result.contains(r#""via":"overlay""#), "{result}");
    // SAFETY: the opt-in hosted fixture alone is moved, without activation.
    unsafe {
        SetWindowPos(target, None, 160, 180, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER).unwrap();
    }
    let moved = d.receive(r#""kind":"moved""#);
    assert!(moved.contains("btn"), "{moved}");
    let mut r = RECT::default();
    // SAFETY: query our own click-through window.
    unsafe {
        GetWindowRect(guide_hwnd().unwrap(), &mut r).unwrap();
    }
    assert_eq!([r.left, r.top], [160, 180]);
    // Rapid consecutive moves (faster than the 50ms layout refresh) must follow
    // without wiping existing kept marks.
    // SAFETY: move only the opt-in hosted fixture without activation.
    unsafe {
        SetWindowPos(target, None, 180, 195, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER).unwrap();
        std::thread::sleep(Duration::from_millis(10));
        SetWindowPos(target, None, 200, 210, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER).unwrap();
    }
    let settle_end = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(ov) = guide_hwnd() {
            // SAFETY: query our own click-through window.
            unsafe {
                GetWindowRect(ov, &mut r).unwrap();
            }
            if [r.left, r.top] == [200, 210] {
                break;
            }
        }
        assert!(
            Instant::now() < settle_end,
            "overlay failed to follow rapid moves; rect={:?}",
            [r.left, r.top]
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let result = d.command("point 151 136");
    assert!(
        result.contains("stale_target") || result.contains("no_frame_mapping"),
        "{result}"
    );
    d.session.set_drawing_paused(true).unwrap();
    d.receive(r#""kind":"paused""#);
    assert!(guide_hwnd().is_none());
    assert!(d.command("point 150 136").contains("draw_paused"));
    d.session.set_drawing_paused(false).unwrap();
    d.receive(r#""kind":"resumed""#);
    d.session.stop();
    d.session.join().unwrap();
    assert!(guide_hwnd().is_none());
}

#[test]
fn guide_single_escape_clears_and_double_escape_stops_the_session() {
    if !enabled() {
        return;
    }
    let _com = win::init().unwrap();
    let fx = fixture();
    focus(&fx);
    let mut d = Desktop::start(&fx, Mode::Guide, true);
    let result = d.command("circle 155 139 19 @where keep");
    assert!(result.contains(r#""via":"overlay""#), "{result}");
    assert!(guide_hwnd().is_some());
    esc(powerdive_windows::keys::EXTRA_INFO);
    assert!(guide_hwnd().is_some(), "agent Escape cleared the user's overlays");
    esc(0);
    let clear = d.receive(r#""kind":"cleared""#);
    assert!(clear.contains("where") && clear.contains(r#""by":"user""#), "{clear}");
    assert!(guide_hwnd().is_none() && !d.session.is_finished());
    let result = d.command("highlight 118 124 100 24");
    assert!(result.contains(r#""via":"overlay""#), "{result}");
    esc(0);
    esc(0);
    let end = Instant::now() + Duration::from_secs(5);
    while !d.session.is_finished() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(d.session.is_finished(), "double Escape failed to stop the session");
    d.session.join().unwrap();
    assert!(guide_hwnd().is_none());
}

#[test]
fn private_open_only_verifies_the_running_instance_and_never_changes_focus() {
    if !enabled() {
        return;
    }
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let _com = win::init().unwrap();
    let fx = fixture();
    let other = fixture();
    focus(&other);
    let mut d = Desktop::start(&fx, Mode::Background, false);
    let result = d.command("open 'powerdive-fixture.exe'");
    assert!(result.contains("app-running"), "{result}");
    for line in ["open 'Downloads'", "open 'Notepad'", "open 'powerdive-fixture.exe.exe'"] {
        let result = d.command(line);
        assert!(result.contains("off_target_app"), "{line}: {result}");
    }
    // SAFETY: read-only foreground check.
    assert_eq!(unsafe { GetForegroundWindow() }, fixture_window(&other));
    d.session.stop();
    d.session.join().unwrap();
}

#[test]
fn desktop_drive_takeover_and_target_exit_clean_up_overlays_and_holds() {
    if !enabled() {
        return;
    }
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
        VK_F15,
    };
    let _com = win::init().unwrap();
    let down = || unsafe { GetAsyncKeyState(0xA0) } < 0;

    // 1. Managed Drive with overlays + held Shift: untagged user key press triggers
    // takeover, releases Shift, NACKs queued commands, and destroys the overlay.
    let fx = fixture();
    focus(&fx);
    let mut d = Desktop::start(&fx, Mode::Drive, true);
    assert!(d.command("hold shift").contains("hid-events") && down());
    assert!(
        d.command("box 106 116 145 41 green @drive keep")
            .contains(r#""via":"overlay""#)
    );
    assert!(guide_hwnd().is_some());
    d.say(
        "computer.commands",
        r#"{"cmds":[{"cmd_id":"w","frame_seq":1,"line":"wait 10000"},{"cmd_id":"after","frame_seq":1,"line":"press a"}]}"#,
    );
    std::thread::sleep(Duration::from_millis(80));
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_F15,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [key(KEYBD_EVENT_FLAGS(0)), key(KEYEVENTF_KEYUP)];
    // SAFETY: untagged benign key press simulating user takeover on hosted runner.
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) };
    let nack = d.receive("computer.input.nack");
    assert!(nack.contains(r#""scope":"user-input""#), "{nack}");
    assert!(nack.contains(r#""shift""#), "{nack}");
    let end = Instant::now() + Duration::from_secs(5);
    while !d.session.is_finished() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(d.session.is_finished(), "takeover did not stop managed drive");
    d.session.join().unwrap();
    assert!(!down(), "Shift remained held after takeover");
    assert!(guide_hwnd().is_none(), "overlay survived takeover");
    drop(fx);

    // 2. Idle Guide session after task completion: target process exit removes
    // overlays and reports dismissal without waiting for a new frame capture.
    let fx2 = fixture();
    focus(&fx2);
    let mut d = Desktop::start(&fx2, Mode::Guide, true);
    assert!(
        d.command("box 106 116 145 41 green @gone keep")
            .contains(r#""via":"overlay""#)
    );
    assert!(guide_hwnd().is_some());
    d.say(
        "task.updated",
        r#"{"task_id":1,"title":"fixture","state":"done","origin":"user"}"#,
    );
    std::thread::sleep(Duration::from_millis(80));
    drop(fx2);
    let end = Instant::now() + Duration::from_secs(5);
    while guide_hwnd().is_some() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(guide_hwnd().is_none(), "overlay survived target process exit");
    let ev = d.receive("draw.event");
    assert!(
        (ev.contains(r#""kind":"dismissed""#) || ev.contains(r#""kind":"cleared""#)) && ev.contains("gone"),
        "{ev}"
    );
    d.session.stop();
    d.session.join().unwrap();
}
