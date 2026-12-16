<# Run with Windows PowerShell 5.1 on an isolated interactive runner only. #>
param(
  [Parameter(Mandatory = $true)] [string] $Executable,
  [Parameter(Mandatory = $true)] [string] $OutputDirectory,
  [switch] $IsolatedMachine
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (-not $IsolatedMachine) { throw 'Use only on an isolated Windows runner.' }
Add-Type -AssemblyName UIAutomationClient
Add-Type -AssemblyName UIAutomationTypes
Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class FixtureWindow {
  [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out Rect rect);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hwnd, IntPtr hdc, uint flags);
}
'@
$Exe = (Resolve-Path -LiteralPath $Executable).Path
$Output = [IO.Path]::GetFullPath($OutputDirectory)
New-Item -ItemType Directory -Force -Path $Output | Out-Null
$process = Start-Process -FilePath $Exe -WindowStyle Hidden -PassThru
$checks = [Collections.Generic.List[object]]::new()
$root = $null
function Wait-Until([scriptblock] $Check, [string] $Description, [int] $Seconds = 30) {
  $deadline = [DateTime]::UtcNow.AddSeconds($Seconds)
  do {
    if ($process.HasExited) { throw "Desktop exited during $Description (exit $($process.ExitCode))" }
    $value = & $Check
    if ($value) { return $value }
    Start-Sleep -Milliseconds 200
  } while ([DateTime]::UtcNow -lt $deadline)
  throw "Timed out: $Description"
}
function Find-Control([string] $Name) {
  $condition = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::NameProperty, $Name)
  $root.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $condition)
}
function Click-Control([string] $Name) {
  $control = Wait-Until { $node = Find-Control $Name; if ($node -and $node.Current.IsEnabled) { $node } } "enabled $Name"
  $pattern = $control.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern)
  $pattern.Invoke()
}
function Snapshot([string] $Name) {
  $handle = [IntPtr]$root.Current.NativeWindowHandle
  $rect = New-Object FixtureWindow+Rect
  if (-not [FixtureWindow]::GetWindowRect($handle, [ref]$rect)) { throw 'Cannot read app window bounds' }
  $bitmap = New-Object System.Drawing.Bitmap(($rect.Right - $rect.Left), ($rect.Bottom - $rect.Top))
  $graphics = [Drawing.Graphics]::FromImage($bitmap)
  $dc = $graphics.GetHdc()
  try {
    if (-not [FixtureWindow]::PrintWindow($handle, $dc, 2)) { throw 'App window capture failed' }
  } finally { $graphics.ReleaseHdc($dc); $graphics.Dispose() }
  try { $bitmap.Save((Join-Path $Output "$Name.png"), [Drawing.Imaging.ImageFormat]::Png) }
  finally { $bitmap.Dispose() }
}
try {
  $root = Wait-Until {
    $condition = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::ProcessIdProperty, $process.Id)
    [System.Windows.Automation.AutomationElement]::RootElement.FindFirst([System.Windows.Automation.TreeScope]::Children, $condition)
  } 'desktop window'
  Wait-Until { Find-Control 'What would you like to do?' } 'rendered initial page' | Out-Null
  Wait-Until { Find-Control 'Sharing off' } 'initial sharing state' | Out-Null
  Snapshot 'desktop-start'
  $checks.Add(@{check='initial-render'; passed=$true})
  Click-Control 'Use example'
  Click-Control 'Review task'
  Wait-Until { Find-Control 'Review your task' } 'consent dialog' | Out-Null
  Snapshot 'desktop-consent'
  $checks.Add(@{check='review-before-start'; passed=$true})
  Click-Control 'Run sample'
  Wait-Until { Find-Control 'Clear last task' } 'task controls' | Out-Null
  Wait-Until {
    $clear = Find-Control 'Clear last task'
    $stop = Find-Control 'Stop'
    if ($clear -and $clear.Current.IsEnabled -and (-not $stop -or $stop.Current.IsOffscreen)) { $true }
  } 'offline demo complete' 45 | Out-Null
  Wait-Until { Find-Control 'Completed' } 'successful task outcome' | Out-Null
  Snapshot 'desktop-demo'
  $checks.Add(@{check='offline-demo'; passed=$true})
  Click-Control 'Clear last task'
  Wait-Until { Find-Control 'What would you like to do?' } 'cleared task' | Out-Null
  Click-Control 'Settings'
  Wait-Until { Find-Control 'Save settings' } 'settings content' | Out-Null
  Snapshot 'desktop-settings'
  $checks.Add(@{check='settings'; passed=$true})
} finally {
  $checks | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $Output 'desktop-ui-results.json') -Encoding UTF8
  if (-not $process.HasExited) {
    # Only the app started by this test; its Job Object cleans up its own brain.
    Stop-Process -Id $process.Id -Force -ErrorAction SilentlyContinue
    $process.WaitForExit(10000) | Out-Null
  }
}
Write-Host 'Desktop UI smoke test passed using real Windows UI Automation.'
