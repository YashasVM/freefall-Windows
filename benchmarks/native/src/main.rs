//! Isolated-desktop component timings, with fixture-observed success.
//! No model inference: never describe these measurements as agent task scores.

#[cfg(not(windows))]
fn main() {
    eprintln!("Native benchmark requires Windows and an isolated desktop.");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    if let Err(error) = bench::run() {
        eprintln!("benchmark: {error}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod bench {
    use powerdive_client_core::backend::{AxAction, Backends};
    use powerdive_client_core::privacy::{self, CaptureScope, TargetBinding};
    use powerdive_windows::win;
    use serde_json::{Value, json};
    use std::io::{BufRead, BufReader};
    use std::process::{Child, Command, Stdio};
    use std::sync::mpsc::{Receiver, channel};
    use std::time::{Duration, Instant};

    struct Fixture(Child);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn sample(
        backends: &mut Backends,
        target: TargetBinding,
        scope: &CaptureScope,
        messages: &Receiver<String>,
        expected: &mut String,
        index: usize,
    ) -> Result<Value, String> {
        let start = Instant::now();
        let display = scope.display();
        let bounds = backends
            .capture
            .display_bounds(display)
            .ok_or("display disappeared")?;
        let plan = privacy::plan_capture(scope, bounds, &backends.capture.windows())
            .map_err(|_| "target is not capturable")?;
        let frame = backends.capture.grab(display, &plan)?;
        if frame.owner != Some(target) || frame.jpeg.is_empty() {
            return Err("private capture ownership or JPEG check failed".into());
        }
        let capture = Instant::now();
        let nodes = backends
            .ax
            .tree(target, plan.region, [frame.width, frame.height])?;
        let (table, _) = privacy::element_table(&nodes, target, [frame.width, frame.height]);
        let fields: Vec<_> = table.iter().filter(|e| e.role == "field").collect();
        if fields.len() != 1 {
            return Err("fixture did not expose exactly one non-password field".into());
        }
        let button = table
            .iter()
            .find(|e| e.title.as_deref() == Some("Press me"))
            .ok_or("fixture button missing")?;
        let observed = Instant::now();
        let chunk = format!("|{index}");
        backends
            .ax
            .act(target, fields[0], &AxAction::Insert(chunk.clone()))?;
        expected.push_str(&chunk);
        let first = Instant::now();
        backends.ax.act(target, button, &AxAction::Press)?;
        let dispatched = Instant::now();
        let acknowledgment = messages
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "fixture result timeout")?;
        if acknowledgment != format!("pressed name={expected}") {
            return Err(format!(
                "fixture observed {acknowledgment:?}, expected {:?}",
                format!("pressed name={expected}")
            ));
        }
        let end = Instant::now();
        Ok(json!({
            "capture_jpeg_ms": (capture-start).as_secs_f64()*1000.0,
            "uia_query_ms": (observed-capture).as_secs_f64()*1000.0,
            "uia_insert_ms": (first-observed).as_secs_f64()*1000.0,
            "uia_invoke_ms": (dispatched-first).as_secs_f64()*1000.0,
            "fixture_feedback_ms": (end-dispatched).as_secs_f64()*1000.0,
            "total_ms": (end-start).as_secs_f64()*1000.0,
            "frame_width": frame.width, "frame_height": frame.height,
            "jpeg_bytes": frame.jpeg.len(), "success": true
        }))
    }

    pub fn run() -> Result<(), String> {
        let args: Vec<_> = std::env::args().skip(1).collect();
        if args.first().map(String::as_str) != Some("--allow-desktop") || args.len() != 4 {
            return Err("usage: --allow-desktop <absolute fixture.exe> <label> <source-commit>; isolated machine only".into());
        }
        let exe = std::path::Path::new(&args[1]);
        if !exe.is_absolute() || !exe.is_file() {
            return Err("fixture must be an absolute executable path".into());
        }
        win::init()?;
        let setup = Instant::now();
        let mut fixture = Fixture(
            Command::new(exe)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .map_err(|e| format!("fixture launch: {e}"))?,
        );
        let pid = fixture.0.id();
        let output = fixture
            .0
            .stdout
            .take()
            .ok_or("fixture stdout unavailable")?;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let ready = rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| "fixture readiness timeout")?;
        if ready != format!("ready pid={pid}") {
            return Err("wrong fixture readiness".into());
        }
        let until = Instant::now() + Duration::from_secs(10);
        let target = loop {
            if let Ok(target) = win::find_target("powerdive-fixture") {
                if target.pid != pid {
                    return Err("another fixture instance is running".into());
                }
                break target;
            }
            if Instant::now() >= until {
                return Err("fixture target not found".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let mut backends = win::backends(Some(target))?;
        let displays = backends.capture.displays();
        if displays.len() != 1 {
            return Err("controlled benchmark requires exactly one display".into());
        }
        let display = displays[0].id;
        let scope = CaptureScope::Private {
            display,
            binding: target,
            name: "powerdive-fixture".into(),
        };
        let setup_ms = setup.elapsed().as_secs_f64() * 1000.0;
        let mut expected = String::new();
        let first = sample(&mut backends, target, &scope, &rx, &mut expected, 0)?;
        let mut samples = Vec::new();
        for index in 1..=23 {
            // Allow the prior edit to paint; this spacing is outside measured time.
            std::thread::sleep(Duration::from_millis(100));
            let start = Instant::now();
            let value = match sample(&mut backends, target, &scope, &rx, &mut expected, index) {
                Ok(value) => value,
                Err(error) => {
                    json!({"success": false, "error": error, "elapsed_ms": start.elapsed().as_secs_f64()*1000.0})
                }
            };
            if index > 3 {
                samples.push(value);
            } else if value["success"] != true {
                let detail = value["error"].as_str().unwrap_or("unknown error");
                return Err(format!(
                    "warmup {index} failed ({detail}); no valid baseline"
                ));
            }
        }
        let succeeded = samples.iter().filter(|s| s["success"] == true).count();
        println!("{}", serde_json::to_string_pretty(&json!({
            "protocol": "powerdive-native-components-v1", "label": args[2], "source_commit": args[3],
            "scope": "private fixture capture and UIA, no model or safety gate",
            "environment": {"os": std::env::consts::OS, "arch": std::env::consts::ARCH,
                "cpu": std::env::var("PROCESSOR_IDENTIFIER").ok(), "displays": backends.capture.displays()},
            "settings": {"runs":20,"warmup":3,"spacing_ms":100},
            "setup_ms": setup_ms, "cold_first_sample": first,
            "successes": succeeded, "attempts": samples.len(), "samples": samples
        })).map_err(|e| e.to_string())?);
        if succeeded != 20 {
            return Err("one or more measured trials failed; retained in JSON".into());
        }
        Ok(())
    }
}
