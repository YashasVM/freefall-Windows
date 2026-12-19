<#
.SYNOPSIS
  Reproducible Windows development commands. No desktop input is injected.
.EXAMPLE
  pwsh scripts/windows.ps1 setup
  pwsh scripts/windows.ps1 test
  pwsh scripts/windows.ps1 desktop-build
#>
param(
  [Parameter(Position = 0)]
  [ValidateSet('setup', 'check', 'test', 'build', 'desktop-build', 'desktop-test', 'fixture-test', 'gate', 'msi', 'benchmark', 'brain')]
  [string] $Action = 'check',
  [switch] $Release,
  [switch] $IncludeDesktop,
  [switch] $IncludeLocalSpeech,
  [string] $PythonUrl = '',
  [string] $PythonArchive = '',
  [string] $PythonSha256 = '',
  [string] $Version = '0.2.0',
  [string] $BenchmarkOutput = 'benchmarks/results/latest-local.json'
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$Root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$Python = Join-Path $Root '.venv\Scripts\python.exe'
$Manifest = Join-Path $Root 'clients\Cargo.toml'

function Invoke-Checked {
  param([string] $Program, [string[]] $Arguments)
  & $Program @Arguments
  if ($LASTEXITCODE -ne 0) { throw "$Program failed (exit $LASTEXITCODE)" }
}

Push-Location -LiteralPath $Root
try {
  if ($Action -eq 'setup') {
    if (-not (Test-Path -LiteralPath $Python)) {
      Invoke-Checked uv @('venv', '--python', '3.12', '.venv')
    }
    Invoke-Checked uv @('pip', 'install', '--python', $Python, '-e', '.[dev,voice,local-stt]')
    Write-Host 'Ready. Next: pwsh scripts/windows.ps1 test'
    return
  }
  if (-not (Test-Path -LiteralPath $Python)) { throw 'Run pwsh scripts/windows.ps1 setup first.' }
  switch ($Action) {
    'check' {
      Invoke-Checked cargo @('check', '--locked', '--manifest-path', $Manifest, '-p', 'powerdive-windows')
      Invoke-Checked $Python @('-B', '-c', 'import powerdive, win32api, win32security, ntsecuritycon, win32file, pywintypes; print("Windows brain imports OK")')
    }
    'test' {
      $PriorPython = $env:POWERDIVE_PYTHON
      $PriorE2E = $env:POWERDIVE_WINDOWS_E2E
      try {
        $env:POWERDIVE_PYTHON = $Python
        # Native desktop tests are a separate isolated-runner gate, never implicit.
        $env:POWERDIVE_WINDOWS_E2E = '0'
        Invoke-Checked $Python @('-B', '-m', 'pytest', '-p', 'no:cacheprovider')
        Invoke-Checked $Python @('-B', '-m', 'unittest', 'discover', '-s', 'benchmarks', '-p', 'test_*.py')
        Invoke-Checked cargo @('test', '--locked', '--manifest-path', $Manifest, '-p', 'powerdive-client-core', '-p', 'powerdive-windows')
      } finally {
        $env:POWERDIVE_PYTHON = $PriorPython
        $env:POWERDIVE_WINDOWS_E2E = $PriorE2E
      }
    }
    'build' {
      $BuildArgs = @('build', '--locked', '--manifest-path', $Manifest, '-p', 'powerdive-windows')
      if ($Release) { $BuildArgs += '--release' }
      Invoke-Checked cargo $BuildArgs
    }
    'desktop-build' {
      Push-Location -LiteralPath (Join-Path $Root 'clients\windows-desktop')
      try {
        Invoke-Checked npm.cmd @('ci')
        Invoke-Checked npm.cmd @('run', 'build')
        $BuildArgs = @('build', '--locked')
        if ($Release) { $BuildArgs += '--release' }
        Invoke-Checked cargo $BuildArgs
      } finally { Pop-Location }
    }
    'desktop-test' {
      $PriorDesktopPython = $env:POWERDIVE_DESKTOP_PYTHON
      Push-Location -LiteralPath (Join-Path $Root 'clients\windows-desktop')
      try {
        $env:POWERDIVE_DESKTOP_PYTHON = $Python
        Invoke-Checked npm.cmd @('run', 'build')
        Invoke-Checked npm.cmd @('test')
        Invoke-Checked $Python @('-B', '-m', 'pytest', '-p', 'no:cacheprovider', 'tests/test_bridge.py')
        Invoke-Checked cargo @('clippy', '--all-targets', '--locked', '--', '-D', 'warnings')
        Invoke-Checked cargo @('test', '--locked', '--', '--include-ignored', '--test-threads=1')
      } finally {
        $env:POWERDIVE_DESKTOP_PYTHON = $PriorDesktopPython
        Pop-Location
      }
    }
    'fixture-test' {
      $NodeModules = Join-Path $Root '.tools\browser-tests\node_modules'
      if (-not (Test-Path -LiteralPath $NodeModules)) {
        throw 'Playwright not found in .tools\browser-tests\node_modules.'
      }
      $PriorNodePath = $env:NODE_PATH
      try {
        $env:NODE_PATH = (Resolve-Path -LiteralPath $NodeModules).Path
        Invoke-Checked node @('benchmarks/test_fixture.cjs')
      } finally { $env:NODE_PATH = $PriorNodePath }
    }
    'gate' {
      foreach ($Check in 'pins', 'leaks', 'conflicts', 'workflows') {
        Invoke-Checked $Python @('-B', 'scripts/ci/gate.py', $Check)
      }
    }
    'msi' {
      if (-not $PythonSha256) { throw 'Pass -PythonSha256 <64-hex> and either -PythonUrl or -PythonArchive.' }
      $LocalDotnet = Join-Path $Root '.tools\dotnet'
      $PriorPath = $env:PATH
      $PriorDotnetRoot = $env:DOTNET_ROOT
      $PriorRollForward = $env:DOTNET_ROLL_FORWARD
      try {
        if (Test-Path -LiteralPath (Join-Path $LocalDotnet 'dotnet.exe')) {
          $env:PATH = "$LocalDotnet;$env:PATH"
          $env:DOTNET_ROOT = $LocalDotnet
          $env:DOTNET_ROLL_FORWARD = 'Major'
        }
        $MsiArgs = @{
          PythonSha256 = $PythonSha256
          Version = $Version
        }
        if ($PythonUrl) { $MsiArgs.PythonUrl = $PythonUrl }
        if ($PythonArchive) { $MsiArgs.PythonArchive = $PythonArchive }
        if ($IncludeDesktop) { $MsiArgs.IncludeDesktop = $true }
        if ($IncludeLocalSpeech) { $MsiArgs.IncludeLocalSpeech = $true }
        & (Join-Path $Root 'clients\windows\packaging\build-msi.ps1') @MsiArgs
        if ($LASTEXITCODE -ne 0) { throw "build-msi.ps1 failed (exit $LASTEXITCODE)" }
        $BuiltMsi = Join-Path $Root "clients\windows\packaging\out\Powerdive-$Version-x64.msi"
        $VerifyArgs = @{
          MsiPath = $BuiltMsi
          ExpectedVersion = $Version
        }
        if ($IncludeDesktop) { $VerifyArgs.ExpectDesktop = $true }
        if ($IncludeLocalSpeech) { $VerifyArgs.ExpectLocalSpeech = $true }
        & (Join-Path $Root 'clients\windows\packaging\verify-msi.ps1') @VerifyArgs
        if ($LASTEXITCODE -ne 0) { throw "verify-msi.ps1 failed (exit $LASTEXITCODE)" }
      } finally {
        $env:PATH = $PriorPath
        $env:DOTNET_ROOT = $PriorDotnetRoot
        $env:DOTNET_ROLL_FORWARD = $PriorRollForward
      }
    }
    'benchmark' {
      $Destination = [IO.Path]::GetFullPath((Join-Path $Root $BenchmarkOutput))
      New-Item -ItemType Directory -Force -Path (Split-Path -Parent $Destination) | Out-Null
      $Result = & $Python -B benchmarks/windows_baseline.py --label windows-working-tree
      if ($LASTEXITCODE -ne 0) { throw 'benchmark failed' }
      $Result | Set-Content -LiteralPath $Destination -Encoding utf8
      Write-Host "Saved $Destination (offline component timings, not desktop latency)."
    }
    'brain' {
      Invoke-Checked $Python @('-B', '-m', 'powerdive.cli', 'serve', '--provider', 'fake:demo', '--decider', 'local')
    }
  }
} finally { Pop-Location }
