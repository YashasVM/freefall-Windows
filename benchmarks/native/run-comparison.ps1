[CmdletBinding()]
param(
    [switch]$IsolatedMachine,
    [switch]$BuildOnly,
    [string]$Baseline = '736c8378bb37fabd003f4554ce3ec6a4c71f6af8',
    [string]$Toolchain = '1.98.1',
    [string]$OutputDirectory = '.scratch/native-comparison'
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (-not $BuildOnly -and -not $IsolatedMachine) {
    throw 'This opens and controls a fixture. Use -IsolatedMachine only on a disposable interactive runner.'
}
$root = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$current = (& git -C $root rev-parse HEAD).Trim()
if ($LASTEXITCODE -ne 0) { throw 'Cannot resolve current revision' }
$base = (& git -C $root rev-parse "$Baseline^{commit}").Trim()
if ($LASTEXITCODE -ne 0) { throw 'Baseline commit unavailable; fetch repository history first' }
$output = [IO.Path]::GetFullPath((Join-Path $root $OutputDirectory))
$work = Join-Path $output ([Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $work -Force | Out-Null
$builds = @{}
foreach ($spec in @(@{ Name = 'upstream'; Revision = $base }, @{ Name = 'windows'; Revision = $current })) {
    $source = Join-Path $work $spec.Name
    New-Item -ItemType Directory -Path $source | Out-Null
    $archive = Join-Path $work ($spec.Name + '.tar')
    & git -C $root archive --format=tar --output=$archive $spec.Revision clients
    if ($LASTEXITCODE -ne 0) { throw 'Source archive failed' }
    & tar -xf $archive -C $source
    if ($LASTEXITCODE -ne 0) { throw 'Source extraction failed' }
    $harness = Join-Path $source 'benchmarks/native'
    New-Item -ItemType Directory -Path $harness -Force | Out-Null
    foreach ($file in @('Cargo.toml', 'Cargo.lock', 'src')) {
        Copy-Item -LiteralPath (Join-Path $PSScriptRoot $file) -Destination $harness -Recurse
    }
    & rustup run $Toolchain cargo build --release --locked --manifest-path (Join-Path $harness 'Cargo.toml')
    if ($LASTEXITCODE -ne 0) { throw "Benchmark build failed: $($spec.Name)" }
    $builds[$spec.Name] = @{
        Exe = Join-Path $harness 'target/release/powerdive-native-benchmark.exe'
        Revision = $spec.Revision
        Source = $source
    }
}
# One identical fixture for both implementations, compiled from the baseline.
& rustup run $Toolchain cargo build --release --locked --manifest-path (Join-Path $builds.upstream.Source 'clients/Cargo.toml') -p powerdive-windows --bin powerdive-fixture
if ($LASTEXITCODE -ne 0) { throw 'Fixture build failed' }
$fixture = Join-Path $builds.upstream.Source 'clients/target/release/powerdive-fixture.exe'
if ($BuildOnly) {
    Write-Output "Both revisions and shared fixture compiled; no desktop interaction. Sources: $work"
    return
}
$failed = $false
$reports = @()
# Reverse the second pair to make order effects visible; do not merge the runs.
foreach ($name in @('upstream', 'windows', 'windows', 'upstream')) {
    $index = $reports.Count + 1
    $report = Join-Path $output "$index-$name.json"
    & $builds[$name].Exe --allow-desktop $fixture "$name-$index" $builds[$name].Revision |
        Out-File -LiteralPath $report -Encoding utf8
    if ($LASTEXITCODE -ne 0) { $failed = $true }
    $reports += $report
}
& python (Join-Path $root 'benchmarks/summarize_native.py') $reports[0] $reports[1] |
    Out-File -LiteralPath (Join-Path $output 'forward-summary.json') -Encoding utf8
if ($LASTEXITCODE -ne 0) { $failed = $true }
& python (Join-Path $root 'benchmarks/summarize_native.py') $reports[3] $reports[2] |
    Out-File -LiteralPath (Join-Path $output 'reverse-summary.json') -Encoding utf8
if ($LASTEXITCODE -ne 0) { $failed = $true }
if ($failed) { throw 'Benchmark had failures; inspect retained raw reports before making comparisons' }
Write-Output "Native component reports: $output"
