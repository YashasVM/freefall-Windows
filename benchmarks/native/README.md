# Native Windows component benchmark

Run only on a disposable interactive Windows runner with exactly one display. This executable opens the
Win32 fixture, captures only that process, queries its UI Automation tree, sets a
synthetic field and invokes its button. The fixture's stdout independently confirms
the exact value. It does not use a model, planner, safety gate or desktop shell.

```powershell
cargo build --release --locked --manifest-path clients/Cargo.toml -p powerdive-windows --bin powerdive-fixture
cargo build --release --locked --manifest-path benchmarks/native/Cargo.toml
$fixture = (Resolve-Path clients/target/release/powerdive-fixture.exe).Path
$revision = git rev-parse HEAD
benchmarks/native/target/release/powerdive-native-benchmark.exe --allow-desktop $fixture windows-port $revision > native.json
python benchmarks/summarize_native.py native.json
```

The report retains cold setup/first sample separately, then discards three warmup
samples and records all 20 attempts. Each sample measures private capture/JPEG,
UIA query, field insertion, invocation, fixture acknowledgment and total time.
The 100 ms between samples allows repainting and is excluded from measured latency.
Failures remain in the report and produce a nonzero exit. Cold/warmup failure aborts
the run without a usable baseline. No model accuracy or Skydive score is implied.

For upstream comparison, build this same harness against the audited upstream
source on the same runner, with the same fixture, build profile and toolchain.
Compare source commits as well as environment/settings. Run in reverse order to
check drift; do not claim improvements smaller than run-to-run noise.

`run-comparison.ps1 -IsolatedMachine` automates that comparison against upstream
`736c8378bb37fabd003f4554ce3ec6a4c71f6af8` and the current committed HEAD.
It archives both sources, applies this identical harness, builds with Rust 1.98.1
and a shared upstream fixture, and runs upstream/Windows/Windows/upstream.
Raw reports and separate forward/reverse summaries go to
`.scratch/native-comparison`. Git history must include the baseline commit.
Use `-BuildOnly` to validate both builds without opening any windows.
The Windows port workflow runs the interactive comparison on a hosted runner.
