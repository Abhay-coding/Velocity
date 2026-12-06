param(
    [ValidateRange(1000, 1000000)][int]$Entries = 100000,
    [ValidateRange(2, 100)][int]$Trials = 10,
    [string]$ReportPath = 'target/velocity-speed-test.json',
    [switch]$SkipBuild
)
$ErrorActionPreference = 'Stop'
$output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($ReportPath)
$repo = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $repo
try {
    if (!$SkipBuild) {
        cargo build --locked --release -p velocity-native --example search_bench
        if ($LASTEXITCODE) { throw 'Could not build the corpus generator.' }
        cargo build --locked --release -p velocity-ui --features desktop-acceptance
        if ($LASTEXITCODE) { throw 'Could not build the desktop benchmark.' }
    }
    $target = (Resolve-Path -LiteralPath target).Path
    $stage = Join-Path $target ('velocity-speed-' + [guid]::NewGuid().ToString('N'))
    $null = New-Item -ItemType Directory -Path $stage
    try {
        & target/release/examples/search_bench.exe $stage $Entries --prepare
        if ($LASTEXITCODE) { throw 'Could not prepare the disposable corpus.' }
        $runs = foreach ($run in 1..2) {
            $lines = & ./tools/typing-during-rebuild.ps1 -Entries $Entries -Trials $Trials -ExistingRoot $stage -CompareCount -SkipBuild
            $samples = @(
                foreach ($line in $lines) {
                    if ($line -match '^count-comparison exact=false trial=(\d+) paint_us=(\d+) count_us=(\d+)$') {
                        @{ trial = [int]$Matches[1]; firstRowUs = [long]$Matches[2]; settledUs = [long]$Matches[3] }
                    }
                }
            )
            if ($samples.Count -ne $Trials) { throw "Expected $Trials desktop samples, got $($samples.Count)." }
            $rank = [int][Math]::Ceiling(.95 * $Trials) - 1
            $paint = @($samples.firstRowUs | Sort-Object)
            $settled = @($samples.settledUs | Sort-Object)
            @{ pass = $run; firstRowP95Us = $paint[$rank]; settledP95Us = $settled[$rank]; samples = $samples }
        }
        $report = [ordered]@{
            revision = (git rev-parse HEAD)
            workingTreeDirty = [bool]@(git status --porcelain).Count
            windowsBuild = [Environment]::OSVersion.Version.ToString()
            indexedEntries = $Entries
            renderer = 'winit-femtovg'
            tabs = 1
            preview = 'metadata on demand'
            state = 'fresh app process and folder index each pass, measured queries after warm-up, OS file cache uncontrolled'
            runs = @($runs)
        }
        $directory = [IO.Path]::GetDirectoryName($output)
        $null = [IO.Directory]::CreateDirectory($directory)
        $report | ConvertTo-Json -Depth 7 | Set-Content -LiteralPath $output -Encoding utf8
        "Wrote $output"
    } finally {
        $resolved = (Resolve-Path -LiteralPath $stage).Path
        if ($resolved -ine $stage -or [IO.Path]::GetDirectoryName($resolved) -ine $target) {
            throw 'Unexpected speed test fixture directory.'
        }
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
} finally {
    Pop-Location
}
