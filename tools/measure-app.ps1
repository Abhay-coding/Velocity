# Measures an unchanged Velocity executable from the outside: size, start, index, idle use and quitting.
#   ./tools/measure-app.ps1 -Executable <Velocity.exe> -Fixture <folder from ui/examples/fixture.rs> -Report <file.json>
# A copy runs with its own settings, app data and temporary folder. Nothing is typed or clicked.
param(
    [Parameter(Mandatory)][string]$Executable,
    [Parameter(Mandatory)][string]$Fixture,
    [Parameter(Mandatory)][string]$Report,
    [ValidateRange(1, 100)][int]$Starts = 10,
    [ValidateRange(1, 100)][int]$ColdStarts = 5,
    [ValidateRange(5, 600)][int]$IdleSeconds = 30,
    [switch]$SoftwareRenderer,
    [string]$Query,
    [ValidateRange(1, 100)][int]$QuerySamples = 10,
    [string]$WorkFolder = (Join-Path (Split-Path -Parent $PSScriptRoot) 'target')
)

$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path -LiteralPath $Executable).Path
$root = (Resolve-Path -LiteralPath $Fixture).Path
$output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Report)
$principal = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'Measure without administrator rights, as people use Velocity.' }

# At its start Velocity repairs links to a copy that no longer exists. A measured copy must never take over such a link.
$run = (Get-Item 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run').GetValue('Velocity')
$menu = Get-Item 'HKCU:\Software\Classes\Velocity.Menu' -ErrorAction SilentlyContinue
$folders = Get-Item 'HKCU:\Software\Classes\Directory\shell\Velocity.Folders' -ErrorAction SilentlyContinue
if ($run -or $menu -or $folders) { throw 'Velocity is linked into Windows for this user. Turn those options off before measuring, or use another account.' }

Add-Type -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
public static class VelocityProbe {
    private delegate bool Visitor(IntPtr window, IntPtr data);
    [DllImport("user32.dll")] private static extern bool EnumWindows(Visitor visitor, IntPtr data);
    [DllImport("user32.dll")] private static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
    [DllImport("user32.dll")] private static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] private static extern int GetWindowText(IntPtr window, StringBuilder text, int size);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] private static extern int GetClassName(IntPtr window, StringBuilder text, int size);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr window, uint message, IntPtr first, IntPtr second);
    [DllImport("user32.dll")] public static extern uint GetGuiResources(IntPtr process, uint kind);
    public static IntPtr FindTitle(uint process, string title) { return Find(process, title, null); }
    public static IntPtr FindClass(uint process, string kind) { return Find(process, null, kind); }
    [DllImport("kernel32.dll", CharSet=CharSet.Unicode, SetLastError=true)] private static extern IntPtr CreateFile(string name, uint access, uint share, IntPtr security, uint creation, uint flags, IntPtr template);
    [DllImport("kernel32.dll")] private static extern bool CloseHandle(IntPtr handle);
    private static IntPtr Find(uint wanted, string title, string kind) {
        IntPtr found = IntPtr.Zero;
        EnumWindows(delegate(IntPtr window, IntPtr data) {
            uint owner; GetWindowThreadProcessId(window, out owner);
            if (owner != wanted) return true;
            var text = new StringBuilder(128);
            if (kind == null) {
                if (!IsWindowVisible(window)) return true;
                GetWindowText(window, text, text.Capacity);
                if (text.ToString() != title) return true;
            } else {
                GetClassName(window, text, text.Capacity);
                if (text.ToString() != kind) return true;
            }
            found = window; return false;
        }, IntPtr.Zero);
        return found;
    }
    // Opening a file without buffering makes Windows drop its cached pages, unless a process uses it.
    public static void Forget(string file) {
        IntPtr handle = CreateFile(file, 0x80000000, 1, IntPtr.Zero, 3, 0x20000000, IntPtr.Zero);
        if (handle == new IntPtr(-1)) throw new System.ComponentModel.Win32Exception();
        CloseHandle(handle);
    }
}
"@

function Get-Summary([double[]]$Values) {
    $sorted = @($Values | Sort-Object)
    $at = { param($share) $sorted[[Math]::Max(0, [int][Math]::Ceiling($share * $sorted.Count) - 1)] }
    $summary = [ordered]@{
        samples = $sorted.Count
        min = $sorted[0]
        p50 = (& $at .5)
        p95 = (& $at .95)
        max = $sorted[-1]
        values = @($Values | ForEach-Object { [Math]::Round($_, 3) })
    }
    if ($sorted.Count -ge 100) { $summary.p99 = & $at .99 }
    $summary
}

$target = [IO.Directory]::CreateDirectory($WorkFolder).FullName
$stage = Join-Path $target ('velocity-measure-' + [guid]::NewGuid().ToString('N'))
$null = [IO.Directory]::CreateDirectory($stage)
$binary = Join-Path $stage 'velocity-measured.exe'
$script:number = 0

function Start-Velocity {
    $script:number++
    $log = Join-Path $stage "run-$script:number.log"
    $launch = [Diagnostics.ProcessStartInfo]::new($binary)
    $launch.WorkingDirectory = $stage
    $launch.UseShellExecute = $false
    $launch.RedirectStandardOutput = $true
    $launch.EnvironmentVariables['LOCALAPPDATA'] = Join-Path $stage 'profile'
    $launch.EnvironmentVariables['TEMP'] = Join-Path $stage 'temp'
    $launch.EnvironmentVariables['TMP'] = Join-Path $stage 'temp'
    $launch.EnvironmentVariables['RUST_LOG'] = 'velocity_native=info,warn'
    $launch.EnvironmentVariables.Remove('SLINT_BACKEND')
    $process = [Diagnostics.Process]::new()
    $process.StartInfo = $launch
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $null = $process.Start()
    $text = $process.StandardOutput.ReadToEndAsync()
    $window = [IntPtr]::Zero
    while ($window -eq [IntPtr]::Zero) {
        if ($process.HasExited) { throw "Velocity ended with code $($process.ExitCode) before its window opened. $($text.Result)" }
        if ($watch.Elapsed.TotalSeconds -gt 60) { $process.Kill(); $process.WaitForExit(); throw 'No window opened within 60 seconds.' }
        $window = [VelocityProbe]::FindTitle($process.Id, 'Velocity')
        if ($window -eq [IntPtr]::Zero) { [Threading.Thread]::Sleep(1) }
    }
    $visible = $watch.Elapsed.TotalMilliseconds
    # The message loop answers once the first frame has been handled.
    $null = $process.WaitForInputIdle(30000)
    @{ process = $process; text = $text; visible = $visible; idle = $watch.Elapsed.TotalMilliseconds; started = $process.StartTime.ToUniversalTime(); log = $log }
}

function Stop-Velocity($Run) {
    # The same message that Windows sends when someone chooses Quit in the tray menu. The menu
    # library numbers its items from 1000: the menu itself, Show search, then Quit.
    $tray = [VelocityProbe]::FindClass($Run.process.Id, 'tray_icon_app')
    if ($tray -eq [IntPtr]::Zero) { throw 'The tray window was not found.' }
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $null = [VelocityProbe]::PostMessage($tray, 0x111, [IntPtr]1002, [IntPtr]::Zero)
    if (!$Run.process.WaitForExit(20000)) { throw 'Velocity did not quit within 20 seconds.' }
    $time = $watch.Elapsed.TotalMilliseconds
    if ($Run.process.ExitCode) { throw "Velocity quit with code $($Run.process.ExitCode)." }
    [IO.File]::WriteAllText($Run.log, $Run.text.Result)
    $time
}

function Read-Index($Run) {
    # Times come from the log of the app itself, measured from the start of the process.
    $events = foreach ($line in [IO.File]::ReadAllLines($Run.log)) {
        $line = $line -replace "\x1b\[[0-9;]*m", ''
        if ($line -match '^(\S+Z)\s.*(First searchable root published|Published search snapshot)') {
            $when = [DateTimeOffset]::Parse($Matches[1], [Globalization.CultureInfo]::InvariantCulture).UtcDateTime
            $entries = if ($line -match 'entries=(\d+)') { [int]$Matches[1] } else { 0 }
            @{ ready = $line -like '*First searchable*'; entries = $entries; ms = ($when - $Run.started).TotalMilliseconds }
        }
    }
    @{
        ready = @($events | Where-Object { $_.ready })[0].ms
        last = @($events | Where-Object { !$_.ready })[-1].ms
        entries = @($events | Where-Object { !$_.ready })[-1].entries
    }
}

function Wait-Quiet($Process, [int]$Limit = 300) {
    # Index checks run in the background. Quiet means two seconds with less than 2% of one processor.
    $deadline = [DateTime]::UtcNow.AddSeconds($Limit)
    $quiet = 0
    while ($quiet -lt 4) {
        if ([DateTime]::UtcNow -gt $deadline) { return $false }
        $Process.Refresh(); $before = $Process.TotalProcessorTime.TotalMilliseconds
        Start-Sleep -Milliseconds 500
        $Process.Refresh()
        if ($Process.TotalProcessorTime.TotalMilliseconds - $before -lt 10) { $quiet++ } else { $quiet = 0 }
    }
    $true
}

$run = $null
try {
    Copy-Item -LiteralPath $exe -Destination $binary
    foreach ($name in 'profile', 'temp') { $null = [IO.Directory]::CreateDirectory((Join-Path $stage $name)) }
    $config = @('[search]', 'only_roots = true', ('roots = ' + (ConvertTo-Json -InputObject @($root) -Compress)), '[hotkey]', 'key = "Ctrl+Shift+F9"')
    if ($SoftwareRenderer) { $config += @('[ui]', 'software_renderer = true') }
    [IO.File]::WriteAllLines((Join-Path $stage 'config.toml'), [string[]]$config)
    # The question of a first start would stay open over everything else.
    [IO.File]::WriteAllText((Join-Path $stage 'appearance.toml'), "welcomed = true`ntoured = true`nstart_menu = true`n")

    # Nothing saved: the folder is scanned from the beginning.
    $first = foreach ($round in 1..3) {
        Remove-Item -LiteralPath (Join-Path $stage 'profile') -Recurse -Force
        $null = [IO.Directory]::CreateDirectory((Join-Path $stage 'profile'))
        $run = Start-Velocity
        if (!(Wait-Quiet $run.process)) { throw 'The first index did not come to rest.' }
        $run.process.Refresh()
        $peak = $run.process.PeakWorkingSet64; $peakPrivate = $run.process.PeakPagedMemorySize64
        $quit = Stop-Velocity $run
        $index = Read-Index $run
        @{ visible = $run.visible; ready = $index.ready; last = $index.last; entries = $index.entries; peak = $peak; peakPrivate = $peakPrivate; quit = $quit }
        $run = $null
    }

    # Later starts use the saved list and check it in the background.
    $warm = foreach ($round in 0..$Starts) {
        $run = Start-Velocity
        $null = Wait-Quiet $run.process
        $run.process.Refresh()
        $peak = $run.process.PeakWorkingSet64; $peakPrivate = $run.process.PeakPagedMemorySize64
        $quit = Stop-Velocity $run
        $index = Read-Index $run
        # The first one fills the caches of Windows and is not counted.
        if ($round) { @{ visible = $run.visible; idle = $run.idle; ready = $index.ready; last = $index.last; quit = $quit; peak = $peak; peakPrivate = $peakPrivate } }
        $run = $null
    }

    $cold = foreach ($round in 1..$ColdStarts) {
        # Windows keeps a program that has run in memory. A new copy has never run, so it comes from the drive.
        for ($try = 1; Test-Path -LiteralPath $binary; $try++) {
            try { Remove-Item -LiteralPath $binary -Force -ErrorAction Stop } catch { if ($try -ge 20) { throw }; Start-Sleep -Milliseconds 500 }
        }
        Copy-Item -LiteralPath $exe -Destination $binary
        [VelocityProbe]::Forget($binary)
        Start-Sleep -Seconds 1
        $run = Start-Velocity
        $null = Wait-Quiet $run.process
        $null = Stop-Velocity $run
        $run.visible
        $run = $null
    }

    # One long quiet run for memory, processor use, threads and handles.
    $run = Start-Velocity
    $settled = Wait-Quiet $run.process
    Start-Sleep -Seconds 5
    $process = $run.process
    $process.Refresh()
    $before = $process.TotalProcessorTime.TotalMilliseconds
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $samples = while ($watch.Elapsed.TotalSeconds -lt $IdleSeconds) {
        Start-Sleep -Milliseconds 1000
        $process.Refresh()
        @{ private = $process.PrivateMemorySize64; working = $process.WorkingSet64; threads = $process.Threads.Count; handles = $process.HandleCount }
    }
    $cpuTime = $process.TotalProcessorTime.TotalMilliseconds - $before
    $cpu = $cpuTime / $watch.Elapsed.TotalMilliseconds * 100
    $idle = [ordered]@{
        settled = $settled
        seconds = $IdleSeconds
        cpu_time_ms = [Math]::Round($cpuTime, 3)
        cpu_percent_of_one_core = [Math]::Round($cpu, 3)
        private_bytes = Get-Summary ($samples | ForEach-Object { $_.private })
        working_set_bytes = Get-Summary ($samples | ForEach-Object { $_.working })
        threads = Get-Summary ($samples | ForEach-Object { $_.threads })
        handles = Get-Summary ($samples | ForEach-Object { $_.handles })
        gdi_objects = [VelocityProbe]::GetGuiResources($process.Handle, 0)
        user_objects = [VelocityProbe]::GetGuiResources($process.Handle, 1)
        peak_working_set_bytes = $process.PeakWorkingSet64
    }
    $search = $null
    if ($Query) {
        $counts = [System.Collections.Generic.List[int]]::new()
        $durations = for ($sample = 0; $sample -le $QuerySamples; $sample++) {
            $launch = [Diagnostics.ProcessStartInfo]::new($binary)
            $launch.WorkingDirectory = $stage
            $launch.UseShellExecute = $false
            $launch.CreateNoWindow = $true
            $launch.RedirectStandardOutput = $true
            $launch.RedirectStandardError = $true
            foreach ($argument in 'search', '--json', $Query) { $launch.ArgumentList.Add($argument) }
            $watch = [Diagnostics.Stopwatch]::StartNew()
            $queryProcess = [Diagnostics.Process]::Start($launch)
            try {
                $reply = $queryProcess.StandardOutput.ReadToEndAsync()
                $diagnostics = $queryProcess.StandardError.ReadToEndAsync()
                if (!$queryProcess.WaitForExit(20000)) {
                    $queryProcess.Kill()
                    $queryProcess.WaitForExit()
                    throw 'The query did not return within 20 seconds.'
                }
                if ($queryProcess.ExitCode) { throw $diagnostics.Result }
                $page = $reply.Result | ConvertFrom-Json
                $counts.Add($page.results.Count)
                if ($sample) { $watch.Elapsed.TotalMilliseconds }
            } finally {
                $queryProcess.Dispose()
            }
        }
        $search = [ordered]@{
            query = $Query
            round_trip_ms = Get-Summary $durations
            returned_counts = @($counts | Sort-Object -Unique)
        }
    }
    $null = Stop-Velocity $run
    $run = $null

    $result = [ordered]@{
        software_renderer = [bool]$SoftwareRenderer
        executable_bytes = (Get-Item -LiteralPath $exe).Length
        executable_sha256 = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash.ToLowerInvariant()
        windows = [Environment]::OSVersion.Version.ToString()
        logical_processors = [Environment]::ProcessorCount
        indexed_entries = @($first)[0].entries
        first_start = [ordered]@{
            window_visible_ms = Get-Summary ($first | ForEach-Object { $_.visible })
            index_ready_ms = Get-Summary ($first | ForEach-Object { $_.ready })
            index_finished_ms = Get-Summary ($first | ForEach-Object { $_.last })
            peak_working_set_bytes = Get-Summary ($first | ForEach-Object { $_.peak })
            peak_private_bytes = Get-Summary ($first | ForEach-Object { $_.peakPrivate })
        }
        warm_start = [ordered]@{
            window_visible_ms = Get-Summary ($warm | ForEach-Object { $_.visible })
            input_idle_ms = Get-Summary ($warm | ForEach-Object { $_.idle })
            index_ready_ms = Get-Summary ($warm | ForEach-Object { $_.ready })
            last_publication_ms = Get-Summary ($warm | ForEach-Object { $_.last })
            peak_working_set_bytes = Get-Summary ($warm | ForEach-Object { $_.peak })
            peak_private_bytes = Get-Summary ($warm | ForEach-Object { $_.peakPrivate })
        }
        start_of_a_new_copy = [ordered]@{ window_visible_ms = Get-Summary $cold }
        idle = $idle
        search = $search
        quit_ms = Get-Summary ($warm | ForEach-Object { $_.quit })
    }
    $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($output))
    [IO.File]::WriteAllText($output, ($result | ConvertTo-Json -Depth 6))
    "Wrote $output"
} finally {
    if ($run -and !$run.process.HasExited) { $run.process.Kill(); $run.process.WaitForExit() }
    $resolved = (Resolve-Path -LiteralPath $stage).Path
    if ($resolved -ine $stage -or [IO.Path]::GetDirectoryName($resolved) -ine $target.TrimEnd('\')) { throw 'Unexpected measurement folder.' }
    # A virus scanner can hold on to a program for a moment after it ends.
    for ($try = 1; Test-Path -LiteralPath $resolved; $try++) {
        try { Remove-Item -LiteralPath $resolved -Recurse -Force -ErrorAction Stop } catch {
            if ($try -ge 20) { Write-Warning "Could not delete $resolved. $_"; break }
            Start-Sleep -Milliseconds 500
        }
    }
}
