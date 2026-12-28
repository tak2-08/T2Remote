# Creates desktop and Start menu icons for T2Remote.
# Usage: .\shortcuts.ps1 [path to T2Remote.exe]   (default: next to this script)
param([string]$Exe)
if (-not $Exe) { $Exe = Join-Path $PSScriptRoot 'T2Remote.exe' }
if (-not (Test-Path $Exe)) { throw "T2Remote.exe not found: $Exe" }
$shell = New-Object -ComObject WScript.Shell
foreach ($folder in 'Desktop', 'Programs') {
    $link = Join-Path ([Environment]::GetFolderPath($folder)) 'T2Remote.lnk'
    $shortcut = $shell.CreateShortcut($link)
    $shortcut.TargetPath = $Exe
    $shortcut.WorkingDirectory = Split-Path $Exe
    $shortcut.IconLocation = "$Exe,0"
    $shortcut.Description = 'T2Remote'
    $shortcut.Save()
    "created $link : $(Test-Path $link)"
}
