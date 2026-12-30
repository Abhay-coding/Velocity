# Runs every measurement that versions are compared with, and writes one JSON file per part.
#   . ./tools/build-env.ps1 -Release
#   ./tools/measure-baseline.ps1 -Build -Output roadmaps/<version>/measurements/<name>
# Parts: app (the plain release executable), engine (search without a window), typing (key to painted
# result) and desktop (folders, selection, previews, copies). All data is made up and lies below target.
param(
    [Parameter(Mandatory)][string]$Output,
    [ValidateSet('app', 'engine', 'typing', 'desktop')][string[]]$Parts = @('app', 'engine', 'typing', 'desktop'),
    [ValidateRange(1000, 1000000)][int[]]$Entries = @(1000, 10000, 100000),
    [string]$Executable,
    [string]$OtherDrive,
    [ValidateRange(1, 100)][int]$Rounds = 5,
    [ValidateRange(5, 100)][int]$TypingTrials = 100,
    [switch]$Endurance,
    [switch]$PreviewStress,
    [switch]$Responsiveness,
    [switch]$SoftwareRenderer,
    [switch]$Build
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$results = [IO.Directory]::CreateDirectory($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Output)).FullName
if ($Executable) { $Executable = (Resolve-Path -LiteralPath $Executable).Path }

function Get-Summary([double[]]$Values) {
    $sorted = @($Values | Sort-Object)
    $at = { param($share) $sorted[[Math]::Max(0, [int][Math]::Ceiling($share * $sorted.Count) - 1)] }
    $summary = [ordered]@{ samples = $sorted.Count; min = $sorted[0]; p50 = (& $at .5); p95 = (& $at .95) }
    # With fewer samples this would only repeat the slowest one.
    if ($sorted.Count -ge 100) { $summary.p99 = (& $at .99) }
    $summary.max = $sorted[-1]
    $summary
}
function Wait-Quiet {
    # What other programs use while nothing is measured. A build or a virus scan would double some of the times.
    $deadline = (Get-Date).AddMinutes(10)
    do {
        $loads = 1..5 | ForEach-Object { Start-Sleep -Seconds 1; (Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'").PercentProcessorTime }
        $load = [Math]::Round(($loads | Measure-Object -Average).Average, 1)
    } while ($load -ge 10 -and (Get-Date) -lt $deadline)
    if ($load -ge 10) { Write-Warning "Other programs use $load% of the processor. Do not compare these results." }
    $load
}
function Save-Result([string]$Name, $Value) {
    $path = Join-Path $results "$Name.json"
    [IO.File]::WriteAllText($path, ($Value | ConvertTo-Json -Depth 8))
    "Wrote $path"
}
function Invoke-Checked([string]$Program, [string[]]$Arguments, [string]$Log) {
    # PowerShell waits for a program with a window only when its output goes into a pipe.
    $lines = & $Program @Arguments | ForEach-Object { $_ }
    $code = $LASTEXITCODE
    if ($Log) { [IO.File]::WriteAllLines((Join-Path $results $Log), [string[]]@($lines)) }
    if ($code) { throw "$([IO.Path]::GetFileName($Program)) ended with code $code. $(@($lines)[-1])" }
    $lines
}

# Nothing is painted while the display is off. Windows forgets this request when the script ends.
Add-Type -Namespace Velocity -Name Power -MemberDefinition '[DllImport("kernel32.dll")] public static extern uint SetThreadExecutionState(uint flags);'
$null = [Velocity.Power]::SetThreadExecutionState([Convert]::ToUInt32('80000003', 16))
Push-Location -LiteralPath $repo
$saved = @{}
foreach ($name in 'LOCALAPPDATA', 'TEMP', 'TMP', 'RUST_LOG', 'SLINT_BACKEND', 'VELOCITY_BASELINE', 'VELOCITY_BASELINE_WORK',
    'VELOCITY_BASELINE_OTHER_DRIVE', 'VELOCITY_BASELINE_ROUNDS', 'VELOCITY_BASELINE_ONLY') { $saved[$name] = [Environment]::GetEnvironmentVariable($name) }
$stage = $null
$away = $null
try {
    $data = [IO.Directory]::CreateDirectory((Join-Path $repo 'target/baseline')).FullName
    $triple = 'x86_64-pc-windows-gnullvm'
    $built = Join-Path $repo "target/$triple/release"
    $acceptance = Join-Path $data 'velocity-acceptance.exe'
    $engine = Join-Path $data 'search_bench.exe'
    $tool = Join-Path $repo 'target/debug/examples/fixture.exe'
    if ($Build) {
        if (!$env:CARGO_ENCODED_RUSTFLAGS) { throw 'Load the flags of a release first: . ./tools/build-env.ps1 -Release' }
        $common = @('build', '--release', '--locked', '--target', $triple)
        # Both builds of the app have the same file name, so each one is put aside at once.
        cargo @common --no-default-features -p velocity-ui --bin velocity-ui
        if ($LASTEXITCODE) { throw 'The release build failed.' }
        Copy-Item -LiteralPath (Join-Path $built 'velocity-ui.exe') -Destination (Join-Path $data 'velocity-release.exe') -Force
        cargo @common --no-default-features -p velocity-ui --features desktop-acceptance --bin velocity-ui
        if ($LASTEXITCODE) { throw 'The acceptance build failed.' }
        Copy-Item -LiteralPath (Join-Path $built 'velocity-ui.exe') -Destination $acceptance -Force
        cargo @common -p velocity-native --example search_bench
        if ($LASTEXITCODE) { throw 'The search benchmark did not build.' }
        Copy-Item -LiteralPath (Join-Path $built 'examples/search_bench.exe') -Destination $engine -Force
        # The flags of a release would only make this tool compile everything once more.
        $flags = $env:CARGO_ENCODED_RUSTFLAGS
        $env:CARGO_ENCODED_RUSTFLAGS = $null
        cargo build --locked -p velocity-ui --example fixture
        $code = $LASTEXITCODE
        $env:CARGO_ENCODED_RUSTFLAGS = $flags
        if ($code) { throw 'The fixture tool did not build.' }
    }
    if (!$Executable) { $Executable = Join-Path $data 'velocity-release.exe' }
    Add-Type -AssemblyName System.Windows.Forms
    $system = Get-CimInstance Win32_OperatingSystem
    Save-Result 'environment' ([ordered]@{
        date = (Get-Date -Format o)
        commit = (git rev-parse HEAD)
        uncommitted_changes = [bool]@(git status --porcelain --untracked-files=no).Count
        compiler = (rustc --version)
        toolchain = $env:RUSTUP_TOOLCHAIN
        windows = $system.Version
        processor = (Get-CimInstance Win32_Processor).Name.Trim()
        logical_processors = [Environment]::ProcessorCount
        memory_bytes = (Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory
        free_memory_bytes_at_start = $system.FreePhysicalMemory * 1KB
        power_plan = ((powercfg /getactivescheme) -replace '^.*\((.*)\).*$', '$1')
        power_line = [Windows.Forms.SystemInformation]::PowerStatus.PowerLineStatus.ToString()
    })

    foreach ($count in $Entries) {
        $load = [ordered]@{ entries = $count; other_load_percent_before = Wait-Quiet }
        $fixture = Join-Path $data "fixture-$count"
        if ('app' -in $Parts -or 'desktop' -in $Parts) {
            # Same data as last time, or a new start. An unfinished folder has another digest.
            $record = Join-Path $data "fixture-$count.digest"
            $known = if (Test-Path -LiteralPath $record) { [IO.File]::ReadAllText($record) }
            if (Test-Path -LiteralPath $fixture) {
                $now = Invoke-Checked $tool @('--check', $fixture)
                if (!$known -or $now -ne $known) { throw "$fixture was changed or is incomplete. Delete it and run this again." }
            } else {
                $now = Invoke-Checked $tool @($fixture, "$count")
                if ($known -and $now -ne $known) { throw 'The fixture tool no longer makes the same data.' }
                [IO.File]::WriteAllText($record, $now)
            }
            $now
        }
        if ('app' -in $Parts) {
            & (Join-Path $PSScriptRoot 'measure-app.ps1') -Executable $Executable -Fixture $fixture -Report (Join-Path $results "app-$count.json") -WorkFolder $data -SoftwareRenderer:$SoftwareRenderer
        }

        $corpus = Join-Path $data "corpus-$count"
        if (('engine' -in $Parts -or 'typing' -in $Parts) -and !(Test-Path -LiteralPath $corpus)) {
            $null = [IO.Directory]::CreateDirectory($corpus)
            $null = Invoke-Checked $engine @($corpus, "$count", '--prepare')
        }
        if ('engine' -in $Parts) {
            $env:RUST_LOG = 'warn'
            $lines = Invoke-Checked $engine @($corpus, "$count", '--folder') "engine-$count.txt"
            $speed = [ordered]@{ entries = $count }
            foreach ($line in $lines) {
                if ($line -match '^([\w-]+),samples=\d+,.*values_us=\[(.*)\]$') { $speed["$($Matches[1])_us"] = Get-Summary ([double[]]($Matches[2] -split ', ')) }
                elseif ($line -match '^(\w+),ms=(\d+)$') { $speed["$($Matches[1])_ms"] = [int]$Matches[2] }
                elseif ($line -match '^(memory_\w+),working_set_bytes=(\d+),peak_working_set_bytes=(\d+),private_bytes=(\d+)$') {
                    $speed[$Matches[1]] = [ordered]@{ working_set = [long]$Matches[2]; peak_working_set = [long]$Matches[3]; private = [long]$Matches[4] }
                }
            }
            Save-Result "engine-$count" $speed
        }

        $stage = Join-Path $data ('run-' + [guid]::NewGuid().ToString('N'))
        foreach ($name in 'profile', 'temp', 'work') { $null = [IO.Directory]::CreateDirectory((Join-Path $stage $name)) }
        $env:LOCALAPPDATA = Join-Path $stage 'profile'
        $env:TEMP = $env:TMP = Join-Path $stage 'temp'
        if ('typing' -in $Parts) {
            # The typing script takes the app from here.
            $null = [IO.Directory]::CreateDirectory((Join-Path $repo 'target/release'))
            Copy-Item -LiteralPath $acceptance -Destination (Join-Path $repo 'target/release/velocity-ui.exe') -Force
            $lines = & (Join-Path $PSScriptRoot 'typing-during-rebuild.ps1') -Entries $count -Trials $TypingTrials -ExistingRoot $corpus -CompareCount -SkipBuild
            [IO.File]::WriteAllLines((Join-Path $results "typing-$count.txt"), [string[]]@($lines))
            $trials = foreach ($line in $lines) {
                if ($line -match '^count-comparison exact=false trial=\d+ paint_us=(\d+) count_us=(\d+)$') { @{ paint = [int]$Matches[1] / 1000; count = [int]$Matches[2] / 1000 } }
            }
            if (@($trials).Count -ne $TypingTrials) { throw "Expected $TypingTrials typing samples, got $(@($trials).Count)." }
            Save-Result "typing-$count" ([ordered]@{
                entries = $count
                key_to_first_rows_ms = Get-Summary ($trials | ForEach-Object { $_.paint })
                key_to_exact_count_ms = Get-Summary ($trials | ForEach-Object { $_.count })
            })
        }
        if ('desktop' -in $Parts) {
            $binary = Join-Path $stage 'velocity-acceptance.exe'
            Copy-Item -LiteralPath $acceptance -Destination $binary
            $config = @('[search]', 'only_roots = true', ('roots = ' + (ConvertTo-Json -InputObject @($fixture) -Compress)), '[hotkey]', 'key = "Ctrl+Shift+F9"')
            if ($SoftwareRenderer) { $config += @('[ui]', 'software_renderer = true') }
            [IO.File]::WriteAllLines((Join-Path $stage 'config.toml'), [string[]]$config)
            # The question of a first start would cover the window.
            [IO.File]::WriteAllText((Join-Path $stage 'appearance.toml'), "welcomed = true`ntoured = true`nstart_menu = true`n")
            $env:VELOCITY_BASELINE = $fixture
            $env:VELOCITY_BASELINE_WORK = Join-Path $stage 'work'
            $env:VELOCITY_BASELINE_ROUNDS = "$Rounds"
            if ($Endurance -or $PreviewStress -or $Responsiveness) {
                $desktopParts = @(
                    if ($Endurance) { "endurance" }
                    if ($PreviewStress) { "preview-stress" }
                    if ($Responsiveness) { "responsiveness" }
                )
                $env:VELOCITY_BASELINE_ONLY = $desktopParts -join ","
            }
            if ($OtherDrive) {
                $away = Join-Path $OtherDrive ('velocity-baseline-' + [guid]::NewGuid().ToString('N'))
                $env:VELOCITY_BASELINE_OTHER_DRIVE = [IO.Directory]::CreateDirectory($away).FullName
            }
            $env:RUST_LOG = 'warn'
            if ($SoftwareRenderer) {
                [Environment]::SetEnvironmentVariable('SLINT_BACKEND', $null)
            } else {
                $env:SLINT_BACKEND = 'winit-femtovg'
            }
            $lines = Invoke-Checked $binary @('--browse', (Join-Path $fixture 'samples')) "desktop-$count.txt"
            if (@($lines)[-1] -ne 'baseline finished') { throw "The desktop run stopped early. $(@($lines)[-1])" }
            $times = [ordered]@{}; $waits = @{}
            foreach ($line in $lines) {
                if ($line -match '^baseline (\S+) ms=([\d.]+) wait_ms=([\d.]+)$') {
                    if (!$times.Contains($Matches[1])) { $times[$Matches[1]] = @(); $waits[$Matches[1]] = @() }
                    $times[$Matches[1]] += [double]$Matches[2]; $waits[$Matches[1]] += [double]$Matches[3]
                }
            }
            $desktop = [ordered]@{ entries = $count; failed = @($lines | Where-Object { $_ -like 'baseline-failed*' }) }
            if ($Endurance) {
                $desktop.endurance_rounds = $Rounds
                $desktop.endurance_samples = @($lines | Where-Object { $_ -like 'endurance *' })
            }
            foreach ($name in $times.Keys) {
                $desktop[$name] = [ordered]@{ ms = Get-Summary $times[$name]; longest_window_wait_ms = ($waits[$name] | Measure-Object -Maximum).Maximum }
            }
            Save-Result "desktop-$count" $desktop
        }
        foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name, $saved[$name]) }
        Remove-Item -LiteralPath $stage -Recurse -Force
        $stage = $null
        if ($away) { Remove-Item -LiteralPath $away -Recurse -Force; $away = $null }
        Save-Result "load-$count-$($Parts -join '-')" $load
    }
} finally {
    foreach ($name in $saved.Keys) { [Environment]::SetEnvironmentVariable($name, $saved[$name]) }
    foreach ($left in $stage, $away) { if ($left -and (Test-Path -LiteralPath $left)) { Remove-Item -LiteralPath $left -Recurse -Force } }
    $null = [Velocity.Power]::SetThreadExecutionState([Convert]::ToUInt32('80000000', 16))
    Pop-Location
}
