<#
.SYNOPSIS
  Verify a built Freefall Windows MSI without elevating or modifying Program Files.

.DESCRIPTION
  1. Queries the MSI Property, LaunchCondition and Shortcut tables via Windows Installer COM.
  2. Performs a non-elevated administrative extraction (msiexec /a) into a temporary directory.
  3. Verifies install-root layout (bin\freefall-windows.exe, optional freefall-desktop.exe
     beside brain\python\python.exe, freefall-brain.cmd, LICENSE.txt).
  4. Unless -MetadataOnly is set, executes the extracted bundled Python in both isolated (-I -B)
     and standard (-B) modes to prove freefall and pywin32 ACL modules load after relocation,
     plus checks freefall-windows.exe --help.
#>
param(
  [Parameter(Mandatory = $true)] [string] $MsiPath,
  [string] $ExpectedVersion = '',
  [switch] $ExpectDesktop,
  [switch] $ExpectLocalSpeech,
  [switch] $MetadataOnly
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$ResolvedMsi = (Resolve-Path -LiteralPath $MsiPath).Path

function Invoke-Com {
  param($Target, [string] $Method, [object[]] $Arguments = @())
  return $Target.GetType().InvokeMember($Method, 'InvokeMethod', $null, $Target, $Arguments)
}

function Get-ComProp {
  param($Target, [string] $Property, [object[]] $Arguments = @())
  return $Target.GetType().InvokeMember($Property, 'GetProperty', $null, $Target, $Arguments)
}

function Query-MsiStrings {
  param($Db, [string] $Sql)
  $view = Invoke-Com $Db 'OpenView' @($Sql)
  try {
    Invoke-Com $view 'Execute' $null | Out-Null
    $rows = @()
    while ($true) {
      $rec = Invoke-Com $view 'Fetch' $null
      if ($null -eq $rec) { break }
      $rows += [string](Get-ComProp $rec 'StringData' @(1))
    }
    return $rows
  } finally {
    Invoke-Com $view 'Close' $null | Out-Null
  }
}

$wi = New-Object -ComObject WindowsInstaller.Installer
$db = Invoke-Com $wi 'OpenDatabase' @($ResolvedMsi, 0)

$props = @{}
foreach ($name in 'ProductName', 'Manufacturer', 'UpgradeCode', 'ProductVersion', 'ARPURLINFOABOUT') {
  $vals = @(Query-MsiStrings $db "SELECT Value FROM Property WHERE Property='$name'")
  $props[$name] = if ($vals.Count -gt 0) { $vals[0] } else { '' }
}

if ($props['ProductName'] -ne 'Freefall Windows') { throw "unexpected ProductName: $($props['ProductName'])" }
if ($props['Manufacturer'] -ne 'Freefall Windows contributors') { throw "unexpected Manufacturer: $($props['Manufacturer'])" }
if ($props['UpgradeCode'] -ne '{8A8B4EC6-F11C-4E5F-AE24-C7249787A897}') { throw "unexpected UpgradeCode: $($props['UpgradeCode'])" }
if ($props['UpgradeCode'] -eq '{8CE23E8A-4ACA-422D-93C7-FC73103F1D20}') { throw 'UpgradeCode matches upstream Freefall' }
if ($props['ARPURLINFOABOUT'] -ne 'https://github.com/YashasVM/freefall-Windows') { throw "unexpected ARPURLINFOABOUT: $($props['ARPURLINFOABOUT'])" }
if ($ExpectedVersion -and $props['ProductVersion'] -ne $ExpectedVersion) {
  throw "unexpected ProductVersion: $($props['ProductVersion']), expected $ExpectedVersion"
}

if ($ExpectDesktop) {
  $conditions = @(Query-MsiStrings $db 'SELECT Condition FROM LaunchCondition')
  if (-not ($conditions -match 'WEBVIEW2_MACHINE' -and $conditions -match 'WEBVIEW2_USER')) {
    throw "missing WebView2 LaunchCondition (found: $($conditions -join '; '))"
  }
  $shortcuts = @(Query-MsiStrings $db 'SELECT Shortcut FROM Shortcut')
  if ($shortcuts -notcontains 'FreefallDesktopShortcut') {
    throw "missing FreefallDesktopShortcut (found: $($shortcuts -join ', '))"
  }
}

[Runtime.InteropServices.Marshal]::ReleaseComObject($db) | Out-Null
[Runtime.InteropServices.Marshal]::ReleaseComObject($wi) | Out-Null

$extractRoot = Join-Path ([IO.Path]::GetTempPath()) ("freefall-msi-verify-" + [Guid]::NewGuid().ToString('N'))
$logDirectory = Join-Path (Split-Path -Parent $ResolvedMsi) 'verification-logs'
New-Item -ItemType Directory -Force -Path $logDirectory | Out-Null
$extractLog = Join-Path $logDirectory 'administrative-extract.log'
New-Item -ItemType Directory -Force -Path $extractRoot | Out-Null
try {
  $proc = Start-Process -FilePath 'msiexec.exe' -ArgumentList @('/a', "`"$ResolvedMsi`"", '/qn', '/L*v', "`"$extractLog`"", "TARGETDIR=`"$extractRoot`"") -WindowStyle Hidden -PassThru
  if (-not $proc.WaitForExit(300000)) { throw 'MSI extraction exceeded five minutes; inspect verification-logs' }
  if ($proc.ExitCode -ne 0) {
    if (Test-Path -LiteralPath $extractLog) {
      Select-String -LiteralPath $extractLog -Pattern 'Return value 3|Error [0-9]+|requires' -Context 5, 2 |
        ForEach-Object { Write-Host ($_ | Out-String) }
    }
    throw "msiexec /a failed (exit $($proc.ExitCode)); see $extractLog"
  }

  $cliExe = Get-ChildItem -LiteralPath $extractRoot -Recurse -Filter 'freefall-windows.exe' -File | Select-Object -First 1
  if (-not $cliExe) { throw 'extracted MSI missing bin\freefall-windows.exe' }
  $binDir = $cliExe.Directory
  if ($binDir.Name -ne 'bin') { throw "expected freefall-windows.exe in bin\, found $($binDir.FullName)" }
  $installRoot = $binDir.Parent.FullName

  if ($ExpectDesktop) {
    $desktopExe = Join-Path $installRoot 'freefall-desktop.exe'
    if (-not (Test-Path -LiteralPath $desktopExe)) {
      throw "extracted MSI missing freefall-desktop.exe at install root ($installRoot)"
    }
  }

  if (-not $MetadataOnly) {
    foreach ($rel in 'freefall-brain.cmd', 'LICENSE.txt', 'brain\python\python.exe') {
      $full = Join-Path $installRoot $rel
      if (-not (Test-Path -LiteralPath $full)) { throw "extracted MSI missing $rel" }
    }
    $py = Join-Path $installRoot 'brain\python\python.exe'
    & $py -I -B -c "import freefall, win32security, win32api, ntsecuritycon, win32file, pywintypes; print('MSI Python isolated OK')"
    if ($LASTEXITCODE -ne 0) { throw 'extracted MSI Python failed isolated import check' }
    & $py -B -c "import freefall, win32security, win32api, ntsecuritycon, win32file, pywintypes; print('MSI Python OK')"
    if ($LASTEXITCODE -ne 0) { throw 'extracted MSI Python failed import check' }
    & $py -B -m freefall.cli --help | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'extracted MSI freefall.cli --help failed' }
    if ($ExpectLocalSpeech) {
      & $py -I -B -c "import sounddevice, onnxruntime, onnx_asr; print('MSI local speech OK')"
      if ($LASTEXITCODE -ne 0) { throw 'extracted MSI local speech import failed' }
    }
    $usage = (& $cliExe.FullName --help 2>&1 | Out-String)
    if (($LASTEXITCODE -ne 0 -and $LASTEXITCODE -ne 2) -or ($usage -notmatch 'usage:')) {
      throw "extracted MSI freefall-windows.exe --help failed (exit $LASTEXITCODE): $usage"
    }
    # Run an offline end-to-end check between the extracted bundled brain and extracted CLI.
    $brainLog = Join-Path $extractRoot 'brain.log'
    $brainErr = Join-Path $extractRoot 'brain.err'
    $brainProc = Start-Process -FilePath $py -ArgumentList @('-B', '-m', 'freefall.cli', 'serve', '--host', '127.0.0.1', '--port', '0', '--provider', 'fake:demo', '--decider', 'local') -NoNewWindow -PassThru -RedirectStandardOutput $brainLog -RedirectStandardError $brainErr
    try {
      $wsUrl = ''
      $deadline = (Get-Date).AddSeconds(20)
      while ((Get-Date) -lt $deadline) {
        if (Test-Path -LiteralPath $brainLog) {
          $content = Get-Content -LiteralPath $brainLog -Raw -ErrorAction SilentlyContinue
          if ($content -match '(ws://127\.0\.0\.1:\d+/v1/session)') {
            $wsUrl = $Matches[1]
            break
          }
        }
        if ($brainProc.HasExited) {
          $errText = if (Test-Path -LiteralPath $brainErr) { Get-Content -LiteralPath $brainErr -Raw } else { '' }
          throw "extracted MSI brain exited early ($($brainProc.ExitCode)): $errText"
        }
        Start-Sleep -Milliseconds 150
      }
      if (-not $wsUrl) { throw 'timed out waiting for extracted MSI brain to listen' }
      & $cliExe.FullName --fake --brain $wsUrl --mode dry-run --text 'show me a dry run' --seconds 15 | Out-Null
      if ($LASTEXITCODE -ne 0) { throw "extracted MSI fake-brain E2E dry-run failed (exit $LASTEXITCODE)" }
      Write-Host "MSI extracted brain + CLI fake dry-run OK ($wsUrl)"
    } finally {
      if (-not $brainProc.HasExited) { Stop-Process -Id $brainProc.Id -Force -ErrorAction SilentlyContinue }
    }
  }

  Write-Host "MSI verification PASSED: $ResolvedMsi (ProductVersion=$($props['ProductVersion']), Desktop=$([bool]$ExpectDesktop), MetadataOnly=$([bool]$MetadataOnly))"
} finally {
  $expectedRoot = Join-Path ([IO.Path]::GetTempPath()) (Split-Path -Leaf $extractRoot)
  if ([IO.Path]::GetFullPath($extractRoot) -ne [IO.Path]::GetFullPath($expectedRoot) -or
      (Split-Path -Leaf $extractRoot) -notmatch '^freefall-msi-verify-[a-f0-9]{32}$') {
    throw 'Refusing cleanup outside the generated verification directory'
  }
  if (Test-Path -LiteralPath $extractRoot) {
    Remove-Item -LiteralPath $extractRoot -Recurse -Force -ErrorAction SilentlyContinue
  }
}
