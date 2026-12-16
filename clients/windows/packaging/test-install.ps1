<#
.SYNOPSIS
  Install, repair and uninstall the MSI on a disposable Windows test machine.
.DESCRIPTION
  Explicitly opt in with -IsolatedMachine. Never run on the user's working desktop.
  Refuses an already-installed product. Does not use Win32_Product or reboot.
#>
param(
  [Parameter(Mandatory = $true)] [string] $MsiPath,
  [Parameter(Mandatory = $true)] [string] $OutputDirectory,
  [string] $UpgradeMsiPath,
  [switch] $IsolatedMachine
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (-not $IsolatedMachine) { throw 'This test modifies Windows. Use -IsolatedMachine only on a disposable VM/runner.' }
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
  throw 'Run on an already-elevated disposable runner; this script never elevates itself.'
}
$Msi = (Resolve-Path -LiteralPath $MsiPath).Path
$Output = [IO.Path]::GetFullPath($OutputDirectory)
New-Item -ItemType Directory -Force -Path $Output | Out-Null
function Invoke-ComMethod($Target, [string] $Method, [object[]] $Arguments = @()) {
  $Target.GetType().InvokeMember($Method, 'InvokeMethod', $null, $Target, $Arguments)
}
$installer = New-Object -ComObject WindowsInstaller.Installer
$database = Invoke-ComMethod $installer OpenDatabase @($Msi, 0)
function Read-Property([string] $Name) {
  $view = Invoke-ComMethod $database OpenView @("SELECT Value FROM Property WHERE Property='$Name'")
  try {
    Invoke-ComMethod $view Execute $null | Out-Null
    $record = Invoke-ComMethod $view Fetch $null
    if ($null -eq $record) { throw "missing MSI property $Name" }
    return [string]$record.GetType().InvokeMember('StringData', 'GetProperty', $null, $record, @(1))
  } finally { Invoke-ComMethod $view Close $null | Out-Null }
}
$Product = Read-Property ProductCode
$Version = Read-Property ProductVersion
if ((Read-Property ProductName) -ne 'Freefall Windows') { throw 'unexpected product' }
if ((Read-Property UpgradeCode) -ne '{8A8B4EC6-F11C-4E5F-AE24-C7249787A897}') { throw 'unexpected upgrade identity' }
[Runtime.InteropServices.Marshal]::ReleaseComObject($database) | Out-Null
[Runtime.InteropServices.Marshal]::ReleaseComObject($installer) | Out-Null
$UpgradeProduct = $null
if ($UpgradeMsiPath) {
  $UpgradeMsi = (Resolve-Path -LiteralPath $UpgradeMsiPath).Path
  $installer = New-Object -ComObject WindowsInstaller.Installer
  $database = Invoke-ComMethod $installer OpenDatabase @($UpgradeMsi, 0)
  $UpgradeProduct = Read-Property ProductCode
  $UpgradeVersion = Read-Property ProductVersion
  if ((Read-Property UpgradeCode) -ne '{8A8B4EC6-F11C-4E5F-AE24-C7249787A897}' -or
      [version]$UpgradeVersion -le [version]$Version -or $UpgradeProduct -eq $Product) {
    throw 'upgrade fixture must have the same UpgradeCode, a higher version and a new ProductCode'
  }
  [Runtime.InteropServices.Marshal]::ReleaseComObject($database) | Out-Null
  [Runtime.InteropServices.Marshal]::ReleaseComObject($installer) | Out-Null
}
$Registry = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$Product"
if (Test-Path -LiteralPath $Registry) { throw 'Product is already installed; refusing to replace it.' }
$Install = Join-Path $env:ProgramFiles ("Freefall Test " + [Guid]::NewGuid().ToString('N').Substring(0, 8))
$results = [Collections.Generic.List[object]]::new()
$installed = $false
function Run-Msi([string] $Name, [string[]] $Arguments, [switch] $ExpectFailure) {
  $log = Join-Path $Output "$Name.log"
  $clock = [Diagnostics.Stopwatch]::StartNew()
  $process = Start-Process msiexec.exe -ArgumentList ($Arguments + @('/qn', '/norestart', '/L*v', "`"$log`"")) -WindowStyle Hidden -PassThru
  if (-not $process.WaitForExit(300000)) { throw "$Name exceeded five minutes; inspect the isolated runner" }
  $results.Add(@{step=$Name; exit_code=$process.ExitCode; duration_ms=$clock.Elapsed.TotalMilliseconds})
  if ($ExpectFailure) {
    if ($process.ExitCode -notin @(1603, 1638)) { throw "$Name was not refused as expected (exit $($process.ExitCode))" }
    return
  }
  if ($process.ExitCode -notin @(0, 3010)) { throw "$Name failed with exit $($process.ExitCode); see $log" }
}
try {
  Run-Msi install @('/i', "`"$Msi`"", "INSTALLFOLDER=`"$Install`"")
  $installed = $true
  if (-not (Test-Path -LiteralPath $Registry)) { throw 'installation did not register product' }
  $Python = Join-Path $Install 'brain\python\python.exe'
  $Desktop = Join-Path $Install 'freefall-desktop.exe'
  foreach ($file in $Python, $Desktop, (Join-Path $Install 'bin\freefall-windows.exe')) {
    if (-not (Test-Path -LiteralPath $file)) { throw "missing installed file: $file" }
  }
  & $Python -I -B -c "import freefall, win32security, onnxruntime, onnx_asr; print('Installed brain and local speech OK')"
  if ($LASTEXITCODE -ne 0) { throw 'installed runtime smoke test failed' }
  & powershell.exe -NoProfile -NonInteractive -File (Join-Path $PSScriptRoot 'test-desktop-ui.ps1') -Executable $Desktop -OutputDirectory (Join-Path $Output 'desktop') -IsolatedMachine
  if ($LASTEXITCODE -ne 0) { throw 'installed desktop UI smoke test failed' }
  # Remove only our disposable install's launcher to verify Windows Installer repairs it.
  $Launcher = Join-Path $Install 'freefall-brain.cmd'
  if (-not ([IO.Path]::GetFullPath($Launcher).StartsWith($Install + '\', [StringComparison]::OrdinalIgnoreCase))) {
    throw 'repair fixture path escaped install root'
  }
  Remove-Item -LiteralPath $Launcher
  Run-Msi repair @('/fa', $Product)
  if (-not (Test-Path -LiteralPath $Launcher)) { throw 'repair did not restore launcher' }
  if ($UpgradeProduct) {
    $OldRegistry = $Registry
    Run-Msi upgrade @('/i', "`"$UpgradeMsi`"", "INSTALLFOLDER=`"$Install`"")
    $Product = $UpgradeProduct
    $Registry = "HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\$Product"
    if ((Test-Path -LiteralPath $OldRegistry) -or -not (Test-Path -LiteralPath $Registry)) {
      throw 'upgrade registration did not replace the old product'
    }
    Run-Msi downgrade @('/i', "`"$Msi`"", "INSTALLFOLDER=`"$Install`"") -ExpectFailure
    if (-not (Test-Path -LiteralPath $Desktop) -or -not (Test-Path -LiteralPath $Registry)) {
      throw 'refused downgrade damaged the installed product'
    }
  }
  Run-Msi uninstall @('/x', $Product)
  $installed = $false
  if (Test-Path -LiteralPath $Registry) { throw 'product remains registered after uninstall' }
  if (Test-Path -LiteralPath $Desktop) { throw 'desktop executable remains after uninstall' }
  $results.Add(@{step='verification'; success=$true; version=$Version})
} finally {
  if ($installed) {
    try { Run-Msi cleanup @('/x', $Product) } catch { Write-Warning $_ }
  }
  $results | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $Output 'installer-results.json') -Encoding utf8
}
Write-Host 'Installed, repaired and uninstalled successfully on isolated machine.'
