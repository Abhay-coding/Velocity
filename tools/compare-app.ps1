param(
    [Parameter(Mandatory)][string]$Baseline,
    [Parameter(Mandatory)][string]$Candidate,
    [Parameter(Mandatory)][string]$Fixture,
    [Parameter(Mandatory)][string]$BuildProfile,
    [Parameter(Mandatory)][string]$Output,
    [ValidateRange(1, 10)][int]$Rounds = 2,
    [ValidateRange(1, 100)][int]$Starts = 10,
    [ValidateRange(1, 100)][int]$ColdStarts = 5,
    [ValidateRange(5, 600)][int]$IdleSeconds = 30,
    [string]$Query,
    [ValidateRange(1, 100)][int]$QuerySamples = 20,
    [switch]$SoftwareRenderer
)

$ErrorActionPreference = 'Stop'
$binaries = @{
    baseline = (Resolve-Path -LiteralPath $Baseline).Path
    candidate = (Resolve-Path -LiteralPath $Candidate).Path
}
$fixturePath = (Resolve-Path -LiteralPath $Fixture).Path
$outputPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Output)
if (Test-Path -LiteralPath $outputPath) { throw 'Choose a fresh comparison output folder.' }
$null = [IO.Directory]::CreateDirectory($outputPath)
$parameters = @{
    Fixture = $fixturePath
    Starts = $Starts
    ColdStarts = $ColdStarts
    IdleSeconds = $IdleSeconds
    Query = $Query
    QuerySamples = $QuerySamples
    SoftwareRenderer = $SoftwareRenderer
    WorkFolder = $outputPath
}

$runs = foreach ($round in 1..$Rounds) {
    $order = if ($round % 2) { 'baseline', 'candidate' } else { 'candidate', 'baseline' }
    foreach ($variant in $order) {
        $file = "$round-$variant.json"
        $report = Join-Path $outputPath $file
        & "$PSScriptRoot/measure-app.ps1" @parameters -Executable $binaries[$variant] -Report $report | Write-Host
        [ordered]@{
            round = $round
            variant = $variant
            report = $file
            metrics = Get-Content -LiteralPath $report -Raw | ConvertFrom-Json
        }
    }
}

[ordered]@{
    build_profile = $BuildProfile
    fixture = $fixturePath
    warm_start_samples_per_run = $Starts
    new_copy_samples_per_run = $ColdStarts
    idle_seconds_per_run = $IdleSeconds
    query_samples_per_run = if ($Query) { $QuerySamples } else { 0 }
    runs = @($runs)
    limitations = 'Same machine and fixture required. Launches share the Windows cache. Query latency includes process startup and IPC. Percentiles apply to each run. Idle CPU time excludes launch, indexing and queries.'
} | ConvertTo-Json -Depth 12 | Set-Content -LiteralPath (Join-Path $outputPath 'comparison.json') -Encoding utf8
