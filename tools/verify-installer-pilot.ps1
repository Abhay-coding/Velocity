param(
    [Parameter(Mandatory)][string]$FirstDirectory,
    [Parameter(Mandatory)][string]$NextDirectory,
    [Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$FirstVersion,
    [Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$NextVersion,
    [switch]$UseUniqueInstallFolder
)
$ErrorActionPreference = 'Stop'
if ([version]$NextVersion -le [version]$FirstVersion) { throw 'The second pilot version must be newer.' }
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Use a standard Windows test account.' }
$installName = 'VelocitySearchPilot'
if ($UseUniqueInstallFolder) { $installName += '-' + [guid]::NewGuid().ToString('N') }
$install = Join-Path $env:LOCALAPPDATA $installName
$settings = Join-Path $env:LOCALAPPDATA "Velocity/settings/$installName"
if ((Test-Path -LiteralPath (Join-Path $install 'current/sq.version')) -or (Test-Path -LiteralPath $settings)) {
    throw 'Use a clean, disposable pilot account.'
}
$stage = Join-Path $env:USERPROFILE ('Velocity-pilot-' + [guid]::NewGuid().ToString('N'))
$null = [IO.Directory]::CreateDirectory($stage)
$first = (Resolve-Path -LiteralPath $FirstDirectory).Path
$next = (Resolve-Path -LiteralPath $NextDirectory).Path
$verifier = Join-Path $PSScriptRoot 'verify-installer-artifacts.ps1'
& $verifier -LocalTest -Version $FirstVersion -Directory $first
& $verifier -LocalTest -Version $NextVersion -Directory $next

function Start-PilotProcess([string]$File, [string[]]$Arguments, [string]$Label) {
    $log = Join-Path $stage (($Label -replace '\W+', '-') + '.log')
    $options = @('--log', ('"' + $log + '"')) + $Arguments
    $process = Start-Process -FilePath $File -ArgumentList $options -WindowStyle Hidden -PassThru
    try {
        if (!$process.WaitForExit(120000)) {
            $process.Kill()
            throw "$Label timed out."
        }
        if ($process.ExitCode -ne 0) {
            $diagnostic = Get-Content -LiteralPath $log -Tail 10 -ErrorAction SilentlyContinue
            throw "$Label exited with code $($process.ExitCode). $diagnostic"
        }
    } finally { $process.Dispose() }
}
function Assert-PilotVersion([string]$Version) {
    [xml]$manifest = Get-Content -LiteralPath (Join-Path $install 'current/sq.version') -Raw
    if ($manifest.package.metadata.id -cne 'VelocitySearchPilot' -or $manifest.package.metadata.version -cne $Version) {
        throw "Expected pilot version $Version."
    }
}
function Full-Package([string]$Root) {
    $file = @(Get-ChildItem -LiteralPath $Root -Filter '*-full.nupkg' -File)
    if ($file.Count -ne 1) { throw 'Expected one full package.' }
    return $file[0].FullName
}
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
public static class PilotWindow {
    [DllImport("user32.dll", CharSet=CharSet.Unicode)]
    private static extern IntPtr FindWindow(string className, string title);
    public static IntPtr SearchWindow() { return FindWindow(null, "Velocity Search"); }
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
}
"@

function Test-SearchStartup {
    param([string]$Executable, [string]$WorkingDirectory, [string]$Label, [switch]$OpenFixture)
    $stdout = Join-Path $stage "$Label.log"
    $stderr = Join-Path $stage "$Label.err"
    $previous = $env:SLINT_BACKEND
    $previousLog = $env:RUST_LOG
    $process = $null
    try {
        $env:SLINT_BACKEND = 'winit-software'
        $env:RUST_LOG = 'velocity_ui=debug,velocity_native=info,warn'
        $process = Start-Process -FilePath $Executable -WorkingDirectory $WorkingDirectory -WindowStyle Normal -PassThru -RedirectStandardOutput $stdout -RedirectStandardError $stderr
        $deadline = [DateTime]::UtcNow.AddSeconds(120)
        do {
            $window = [PilotWindow]::SearchWindow()
            [uint32]$owner = 0
            $null = [PilotWindow]::GetWindowThreadProcessId($window, [ref]$owner)
            if ($owner -eq $process.Id -and
                (Select-String -LiteralPath $stdout -SimpleMatch 'First searchable root published' -Quiet)) {
                if (!$OpenFixture) { return }
                $keyboard = New-Object -ComObject WScript.Shell
                if ([PilotWindow]::GetForegroundWindow() -ne $window) {
                    $null = $keyboard.AppActivate('Velocity Search')
                    $null = [PilotWindow]::SetForegroundWindow($window)
                }
                if ([PilotWindow]::GetForegroundWindow() -ne $window) { throw 'The test window did not receive keyboard focus.' }
                $keyboard.SendKeys('pilot-search-result')
                $searchDeadline = [DateTime]::UtcNow.AddSeconds(25)
                do {
                    if (Select-String -LiteralPath $stdout -SimpleMatch 'First search page delivered to UI' -Quiet) {
                        if ([PilotWindow]::GetForegroundWindow() -ne $window) { throw 'The test window lost keyboard focus.' }
                        $keyboard.SendKeys('{ENTER}')
                        break
                    }
                    Start-Sleep -Milliseconds 100
                } while (!$process.HasExited -and [DateTime]::UtcNow -lt $searchDeadline)
                do {
                    if (Select-String -LiteralPath $stdout -Pattern 'Opened search result.*pilot-search-result\.txt' -Quiet) { return }
                    Start-Sleep -Milliseconds 100
                } while (!$process.HasExited -and [DateTime]::UtcNow -lt $searchDeadline)
                throw "$Label did not open the exact fixture."
            }
            Start-Sleep -Milliseconds 100
        } while (!$process.HasExited -and [DateTime]::UtcNow -lt $deadline)
        $messages = Get-Content -LiteralPath $stderr -ErrorAction SilentlyContinue
        throw "$Label did not start search successfully. $messages"
    } finally {
        if ($process -and !$process.HasExited) { $process.Kill(); $process.WaitForExit() }
        if ($process) { $process.Dispose() }
        $env:SLINT_BACKEND = $previous
        $env:RUST_LOG = $previousLog
    }
}

$clock = [Diagnostics.Stopwatch]::StartNew()
$setupOptions = @('--silent')
if ($UseUniqueInstallFolder) { $setupOptions += @('--installto', ('"' + $install + '"')) }
Start-PilotProcess (Join-Path $first 'Velocity-Windows-x64-Setup.exe') $setupOptions 'Per-user setup'
Assert-PilotVersion $FirstVersion
$null = [IO.Directory]::CreateDirectory($settings)
$fixture = [IO.Directory]::CreateDirectory((Join-Path $stage 'fixture')).FullName
[IO.File]::WriteAllText((Join-Path $fixture 'pilot-search-result.txt'), 'Velocity installer and update fixture')
$scope = ConvertTo-Json -InputObject @($fixture) -Compress
$config = Join-Path $settings 'config.toml'
[IO.File]::WriteAllLines($config, [string[]]@('[search]', 'only_roots = true', "roots = $scope"))
[IO.File]::WriteAllText((Join-Path $settings 'shortcut.toml'), 'key = "Ctrl+Shift+F9"')
$before = (Get-FileHash -LiteralPath $config).Hash
$shortcut = (Get-FileHash -LiteralPath (Join-Path $settings 'shortcut.toml')).Hash
$app = Join-Path $install 'current/velocity-ui.exe'
Test-SearchStartup $app (Split-Path -Parent $app) 'installed' -OpenFixture
"standard-user install through first open ms=$($clock.ElapsedMilliseconds)"

# Simulate a partially written staged package, followed by a completed copy.
$incoming = Full-Package $next
$expected = (Get-FileHash -LiteralPath $incoming).Hash
$staged = Join-Path $stage ([IO.Path]::GetFileName($incoming))
$partial = [IO.File]::Create($staged)
try { $partial.WriteByte(0) } finally { $partial.Dispose() }
if ((Get-FileHash -LiteralPath $staged).Hash -eq $expected) { throw 'The damaged staging file passed the hash check.' }
Assert-PilotVersion $FirstVersion
Copy-Item -LiteralPath $incoming -Destination $staged -Force
if ((Get-FileHash -LiteralPath $staged).Hash -ne $expected) { throw 'The completed package failed its hash check.' }
$update = Join-Path $install 'Update.exe'
Start-PilotProcess $update @('--silent', 'apply', '--norestart', '--package', ('"' + $staged + '"')) 'Offline update'
Assert-PilotVersion $NextVersion
if ((Get-FileHash -LiteralPath $config).Hash -ne $before -or
    (Get-FileHash -LiteralPath (Join-Path $settings 'shortcut.toml')).Hash -ne $shortcut) {
    throw 'The update changed user settings.'
}
Test-SearchStartup $app (Split-Path -Parent $app) 'upgraded'
"offline upgrade $FirstVersion to $NextVersion started search and preserved roots and shortcut"

Start-PilotProcess $update @('--silent', 'apply', '--norestart', '--package', ('"' + (Full-Package $first) + '"')) 'Manual rollback'
Assert-PilotVersion $FirstVersion
Test-SearchStartup $app (Split-Path -Parent $app) 'rolled-back'
if ((Get-FileHash -LiteralPath $config).Hash -ne $before) { throw 'Rollback changed the user configuration.' }
Start-PilotProcess $update @('--silent', 'uninstall') 'Per-user uninstall'
if (Test-Path -LiteralPath $app) { throw 'The pilot executable is still installed.' }
if (!(Test-Path -LiteralPath $config)) { throw 'Uninstall removed the separately stored user configuration.' }
$portable = Join-Path $stage 'portable'
Expand-Archive -LiteralPath (Join-Path $next 'Velocity-Windows-x64-Portable.zip') -DestinationPath $portable
Copy-Item -LiteralPath $config -Destination $portable
Test-SearchStartup (Join-Path $portable 'velocity-ui.exe') $portable 'portable'
'pilot passed checksum rejection, offline upgrade, rollback, uninstall and portable search'
