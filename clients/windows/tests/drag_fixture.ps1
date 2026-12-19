# Manual OLE fixture. Run with powershell.exe -STA -File drag_fixture.ps1
# on an isolated interactive test desktop. Close the source to exit.
param([switch]$Reject)
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
$source = New-Object System.Windows.Forms.Form
$target = New-Object System.Windows.Forms.Form
foreach ($form in @($source, $target)) {
    $form.StartPosition = 'Manual'
    $form.ClientSize = New-Object System.Drawing.Size(300, 180)
}
$source.Location = New-Object System.Drawing.Point(40, 100)
$target.Location = New-Object System.Drawing.Point(450, 100)
$source.Text = 'Drag from anywhere inside'
$target.Text = if ($Reject) { 'Reject all drops' } else { 'Drop here' }
$target.AllowDrop = $true
$script:count = 0
$script:origin = $null
$source.Add_MouseDown({
    if ($_.Button -eq 'Left') {
        $size = [System.Windows.Forms.SystemInformation]::DragSize
        $script:origin = New-Object System.Drawing.Rectangle(
            ($_.X - [int]($size.Width / 2)), ($_.Y - [int]($size.Height / 2)), $size.Width, $size.Height)
    }
})
$source.Add_MouseUp({ $script:origin = $null })
$source.Add_MouseMove({
    if ($_.Button -eq 'Left' -and $script:origin -and !$script:origin.Contains($_.Location)) {
        $script:origin = $null
        $effect = $source.DoDragDrop('powerdive-test-item', [System.Windows.Forms.DragDropEffects]::Copy)
        $source.Text = "Source result = $effect"
    }
})
$target.Add_DragEnter({
    if (!$Reject -and $_.Data.GetData('UnicodeText') -eq 'powerdive-test-item') {
        $_.Effect = [System.Windows.Forms.DragDropEffects]::Copy
    } else {
        $_.Effect = [System.Windows.Forms.DragDropEffects]::None
    }
})
$target.Add_DragDrop({
    if (!$Reject -and $_.Data.GetData('UnicodeText') -eq 'powerdive-test-item') {
        $script:count++
        $target.Text = "Received powerdive-test-item x $script:count"
    }
})
$source.Add_Shown({ $target.Show() })
try { [System.Windows.Forms.Application]::Run($source) }
finally { $target.Dispose(); $source.Dispose() }
