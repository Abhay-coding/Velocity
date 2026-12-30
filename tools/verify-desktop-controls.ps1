param(
    [switch]$DefaultHotkey,
    [switch]$PhysicalHotkey,
    [string]$SavedShortcut,
    [switch]$Accessibility,
    [switch]$WorkspaceViews,
    [switch]$Archives,
    [switch]$Discovery,
    [switch]$Integrations,
    [switch]$Software,
    # An optimized build, for timings that say something about the published program.
    [switch]$Release,
    [ValidatePattern('^[a-zA-Z0-9_-]+$')][string]$Target,
    [ValidateSet('1.0', '1.25', '1.5', '1.75', '2.0')][string]$Scale
)

$ErrorActionPreference = 'Stop'
if ($Software -and !$Integrations) { throw 'Software mode requires -Integrations because workspace timing needs GPU frame notifications.' }
if ($Integrations -and ($Discovery -or $Archives -or $WorkspaceViews)) { throw 'Run each desktop suite separately.' }
$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = [Security.Principal.WindowsPrincipal]::new($identity)
if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Run the desktop controls acceptance without elevation.'
}

$repo = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $repo
try {
    $buildArgs = @('build', '--locked', '-p', 'velocity-ui', '--features', 'desktop-acceptance')
    if ($Release) { $buildArgs += '--release' }
    if ($Target) { $buildArgs += @('--target', $Target) }
    cargo @buildArgs
    if ($LASTEXITCODE) { throw "Desktop acceptance build exited with code $LASTEXITCODE." }
    $targetDir = (Resolve-Path -LiteralPath target).Path
    $stage = Join-Path $targetDir ('velocity-controls-' + [Guid]::NewGuid().ToString('N'))
    $healthy = Join-Path $stage 'healthy'
    $reservoir = Join-Path $stage 'reservoir'
    $process = $null
    try {
        foreach ($directory in 'alpha', 'beta', 'dispatch-z-archive') {
            $null = [IO.Directory]::CreateDirectory((Join-Path $healthy $directory))
        }
        $unicodeName = 'report-' + [char]0x540c + [char]0x540d + '.txt'
        [IO.File]::WriteAllText((Join-Path $healthy "alpha/$unicodeName"), 'Alpha desktop test file')
        [IO.File]::WriteAllText((Join-Path $healthy "beta/$unicodeName"), 'Beta desktop test file')
        foreach ($client in 'Acme/2026', 'Orion/2026', 'Orion/2025') {
            $directory = Join-Path $healthy $client
            $null = [IO.Directory]::CreateDirectory($directory)
            [IO.File]::WriteAllText((Join-Path $directory 'client-summary.txt'), $client)
        }
        [IO.File]::WriteAllText((Join-Path $healthy 'report-needle.txt'), 'Rapid typing test file')
        foreach ($name in 'quarterly budget.txt', 'quarterly budget draft.txt', 'qxy.txt') {
            [IO.File]::WriteAllText((Join-Path $healthy $name), 'Typo search fixture')
        }
        $resumeName = 'r' + [char]0xE9 + 'sum' + [char]0xE9 + '.txt'
        [IO.File]::WriteAllText((Join-Path $healthy $resumeName), 'Unicode typo search fixture')
        foreach ($name in 'alpha/plan.pdf', 'alpha/plan draft.pdf', 'beta/plan.pdf') {
            [IO.File]::Create((Join-Path $healthy $name)).Dispose()
        }
        $downloads = [IO.Directory]::CreateDirectory((Join-Path $healthy 'Downloads')).FullName
        $notes = [IO.Directory]::CreateDirectory((Join-Path $healthy 'quick-notes')).FullName
        [IO.File]::WriteAllText((Join-Path $notes 'frequent note.txt'), 'Quick access test file')
        $launcherApps = [IO.Directory]::CreateDirectory((Join-Path $stage 'launcher/apps')).FullName
        $shell = New-Object -ComObject WScript.Shell
        $shortcut = $shell.CreateShortcut((Join-Path $launcherApps 'Fixture App.lnk'))
        $shortcut.TargetPath = Join-Path $env:SystemRoot 'System32/cmd.exe'
        $shortcut.Arguments = '/d /c exit'
        $shortcut.WorkingDirectory = $env:SystemRoot
        $shortcut.WindowStyle = 7
        $shortcut.Save()
        $bookmarks = '{"roots":{"bookmark_bar":{"children":[{"name":"Board Alpha","type":"url","url":"https://example.com/alpha"},{"name":"Board Beta","type":"url","url":"https://example.com/beta"},{"name":"Board Unsafe","type":"url","url":"javascript:alert(1)"}]}}}'
        [IO.File]::WriteAllText((Join-Path $stage 'launcher/Bookmarks'), $bookmarks)
        $today = (Get-Date).Date
        $monday = $today.AddDays(-(([int]$today.DayOfWeek + 6) % 7))
        foreach ($name in 'last-week.pdf', 'outside-week.pdf') {
            [IO.File]::Create((Join-Path $downloads $name)).Dispose()
        }
        [IO.File]::SetLastWriteTime((Join-Path $downloads 'last-week.pdf'), $monday.AddDays(-3).AddHours(12))
        [IO.File]::SetLastWriteTime((Join-Path $downloads 'outside-week.pdf'), $monday.AddDays(-10).AddHours(12))
        for ($index = 1; $index -le 16; $index++) {
            [IO.File]::WriteAllText((Join-Path $healthy ('report-{0:d2}.txt' -f $index)), 'Desktop test file')
        }
        for ($index = 1; $index -le 105; $index++) {
            [IO.File]::Create((Join-Path $healthy ('dispatch-{0:d3}.txt' -f $index))).Dispose()
        }
        for ($index = 0; !$WorkspaceViews -and !$Archives -and !$Discovery -and !$Integrations -and $index -lt 25000; $index++) {
            if (($index % 500) -eq 0) {
                $group = Join-Path $reservoir "group-$index"
                $null = [IO.Directory]::CreateDirectory($group)
            }
            [IO.File]::Create((Join-Path $group "shutdown-$index.txt")).Dispose()
        }
        # Results show the newest files first, so dates in name order keep the expected rows.
        $place = 0
        $now = Get-Date
        Get-ChildItem -LiteralPath $healthy -Recurse | Where-Object { $_.DirectoryName -ne $downloads } | Sort-Object Name, FullName | ForEach-Object {
            $_.LastWriteTime = $now.AddSeconds(-60 - $place)
            $place += 10
        }
        $profileName = if ($Release) { 'release' } else { 'debug' }
        $binary = if ($Target) { Join-Path $targetDir "$Target/$profileName/velocity-ui.exe" } else { Join-Path $targetDir "$profileName/velocity-ui.exe" }
        Copy-Item -LiteralPath $binary -Destination $stage
        $excluded = Join-Path $stage 'phase-three-excluded'
        $null = New-Item -ItemType Directory -Path $excluded
        [IO.File]::WriteAllText((Join-Path $excluded 'excluded-empty-proof.txt'), 'Excluded fixture')
        $roots = ConvertTo-Json -InputObject @($healthy, (Join-Path $stage 'missing'), $excluded) -Compress
        $config = @('[search]', 'only_roots = true', "roots = $roots", '[excludes]', 'patterns = ["**/phase-three-excluded/**"]')
        if ($Integrations) { $config += @('[ui]', 'preview_enabled = false') }
        if (!$DefaultHotkey) { $config += @('[hotkey]', 'key = "Ctrl+Shift+F9"') }
        [IO.File]::WriteAllLines((Join-Path $stage 'config.toml'), [string[]]$config, [Text.UTF8Encoding]::new($false))
        # These scenarios drive workspace controls. The first-run tour has its own checks.
        [IO.File]::WriteAllLines((Join-Path $stage 'appearance.toml'), [string[]]@('welcomed = true', 'toured = true', 'start_menu = true'))
        if ($SavedShortcut) {
            $value = ConvertTo-Json -InputObject $SavedShortcut -Compress
            [IO.File]::WriteAllText((Join-Path $stage 'shortcut.toml'), "key = $value")
        }

        $launch = [Diagnostics.ProcessStartInfo]::new((Join-Path $stage 'velocity-ui.exe'))
        $launch.WorkingDirectory = $stage
        $launch.UseShellExecute = $false
        $launch.RedirectStandardOutput = $true
        $launch.RedirectStandardError = $true
        $launch.EnvironmentVariables['VELOCITY_CONTROLS_ACCEPTANCE'] = $stage
        $launch.EnvironmentVariables['VELOCITY_FIXTURE_SID'] = $identity.User.Value
        # The stand-in for the Recycle Bin is in the temporary folder and has to be on the same drive as the files.
        $temporary = Join-Path $stage 'temp'
        $null = [IO.Directory]::CreateDirectory($temporary)
        $launch.EnvironmentVariables['TEMP'] = $temporary
        $launch.EnvironmentVariables['TMP'] = $temporary
        if ($PhysicalHotkey) { $launch.EnvironmentVariables['VELOCITY_CONTROLS_PHYSICAL_HOTKEY'] = '1' }
        if ($Accessibility) {
            $launch.EnvironmentVariables['VELOCITY_ACCESSIBILITY_ACCEPTANCE'] = '1'
            $launch.EnvironmentVariables['SLINT_SCALE_FACTOR'] = '2'
        }
        if ($Scale) { $launch.EnvironmentVariables['SLINT_SCALE_FACTOR'] = $Scale }
        if ($WorkspaceViews) { $launch.EnvironmentVariables['VELOCITY_WORKSPACE_VIEWS_ONLY'] = '1' }
        if ($Archives) { $launch.EnvironmentVariables['VELOCITY_ARCHIVE_ACCEPTANCE'] = '1' }
        if ($Discovery) { $launch.EnvironmentVariables['VELOCITY_DISCOVERY_ACCEPTANCE'] = '1' }
        if ($Integrations) { $launch.EnvironmentVariables['VELOCITY_INTEGRATIONS_ACCEPTANCE'] = '1' }
        $launch.EnvironmentVariables['SLINT_BACKEND'] = if ($Software) { 'winit-software' } else { 'winit-femtovg' }
        $launch.EnvironmentVariables['RUST_LOG'] = 'velocity_ui::hotkey=debug,warn'
        $checks = if ($Integrations) { 'Windows integration' } elseif ($Discovery) { 'content discovery' } elseif ($Archives) { 'archive browsing and project search' } elseif ($WorkspaceViews) { 'workspace views' } else { 'desktop controls', 'workspace restart' }
        foreach ($check in $checks) {
            if ($check -eq 'workspace restart') { $launch.EnvironmentVariables['VELOCITY_WORKSPACE_RESTART'] = '1' }
            $started = [Diagnostics.Stopwatch]::StartNew()
            $process = [Diagnostics.Process]::Start($launch)
            if ($Integrations) {
                while (!$process.HasExited -and $process.MainWindowHandle -eq [IntPtr]::Zero -and $started.Elapsed.TotalSeconds -lt 10) {
                    Start-Sleep -Milliseconds 10
                    $process.Refresh()
                }
                if ($process.MainWindowHandle -ne [IntPtr]::Zero) {
                    "Preview disabled, first window observed after $($started.ElapsedMilliseconds) ms, executable $((Get-Item -LiteralPath $binary).Length) bytes"
                }
            }
            $out = $process.StandardOutput.ReadToEndAsync()
            $err = $process.StandardError.ReadToEndAsync()
            if (!$process.WaitForExit(90000)) { throw "Acceptance timed out during $check." }
            if ($process.ExitCode -ne 0) { throw "Acceptance exited with code $($process.ExitCode) during $check." }
            $out.GetAwaiter().GetResult()
            $err.GetAwaiter().GetResult()
            $process.Dispose()
            $process = $null
        }
    } finally {
        if ($process) {
            if (!$process.HasExited) { $process.Kill(); $process.WaitForExit() }
            $out.GetAwaiter().GetResult()
            $err.GetAwaiter().GetResult()
            $process.Dispose()
        }
        if (Test-Path -LiteralPath $stage) {
            $resolved = (Resolve-Path -LiteralPath $stage).Path
            if ($resolved -ine $stage -or [IO.Path]::GetDirectoryName($resolved) -ine $targetDir) {
                throw 'Unexpected desktop test fixture path.'
            }
            Remove-Item -LiteralPath $resolved -Recurse -Force
        }
    }
} finally {
    Pop-Location
}
