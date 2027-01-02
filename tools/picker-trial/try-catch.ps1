# Lets you try Velocity as the file window of chosen apps. Nothing is installed and no setting changes.
#   ./tools/picker-trial/try-catch.ps1                          Chrome and Claude
#   ./tools/picker-trial/try-catch.ps1 -Apps notepad.exe        another app
param([string[]]$Apps = @('chrome.exe', 'claude.exe'), [string]$Folder = (Join-Path $env:USERPROFILE 'Downloads'))
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$exe = Join-Path $repo 'target/catch-build/release/velocity-ui.exe'
if (!(Test-Path -LiteralPath $exe)) { $exe = Join-Path $repo 'target/debug/velocity-ui.exe' }
if (!(Test-Path -LiteralPath $exe)) { throw 'The trial has not been built yet.' }
$Folder = (Resolve-Path -LiteralPath $Folder).Path
# A backslash before the closing quote would belong to the name, so a drive root gets two.
if ($Folder.EndsWith('\')) { $Folder += '\' }
$log = Join-Path $repo 'target/verification/catch'
New-Item -ItemType Directory -Force $log | Out-Null
$env:VELOCITY_TRIAL_CATCH = $Apps -join ','
try {
    $trial = Start-Process $exe -ArgumentList '--temporary-folder', "`"$Folder`"" -PassThru -WindowStyle Hidden -RedirectStandardError "$log\try.txt" -RedirectStandardOutput "$log\try-out.txt"
    for ($i = 0; $i -lt 150 -and !$trial.HasExited -and !(Select-String -Quiet -SimpleMatch 'listening=true' "$log\try.txt"); $i++) { Start-Sleep -Milliseconds 100 }
    if ($trial.HasExited -or $i -eq 150) { throw "The trial did not start. See $log\try.txt" }
    Write-Host "Ready for: $($Apps -join ', ')"
    Write-Host 'Click Add file or Upload in one of them. Choose in Velocity and press Open. Esc cancels.'
    Write-Host 'A small "Browse with Velocity" button belongs to the installed Velocity. Quit that one from its tray icon while you try this.'
    Read-Host 'Press Enter here to end the trial' | Out-Null
} finally {
    # A dialog that is still hidden is given back by the trial's second process.
    if ($trial -and !$trial.HasExited) { Stop-Process -Id $trial.Id }
    Remove-Item env:VELOCITY_TRIAL_CATCH -ErrorAction SilentlyContinue
}
