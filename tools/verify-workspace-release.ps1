# Runs the Windows workspace release checks and saves their results locally.
[CmdletBinding()]
param(
    [string]$Report = 'target/verification/workspace.json',
    [switch]$FullUi,
    [switch]$Offline
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false
$root = Split-Path -Parent $PSScriptRoot
Push-Location -LiteralPath $root
try {
    . ./tools/build-env.ps1
    $reportPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Report)
    $reportFolder = Split-Path -Parent $reportPath
    $null = New-Item -ItemType Directory -Path $reportFolder -Force
    $reportName = [IO.Path]::GetFileNameWithoutExtension($reportPath)
    $common = @('test', '--locked')
    if ($Offline) { $common += '--offline' }
    $uiFilters = @('workspace::', 'cleanup::', 'disk_usage::', 'options::', 'shelf::tests', 'bookmarks::', 'detected_formats')
    $uiArguments = $common + @('-p', 'velocity-ui')
    if (!$FullUi) { $uiArguments += @('--') + $uiFilters }
    $checks = @(
        @{ Name = 'core'; Arguments = $common + @('-p', 'velocity-core') }
        @{ Name = 'ui'; Arguments = $uiArguments }
    )

    $results = foreach ($check in $checks) {
        $log = Join-Path $reportFolder "$reportName-$($check.Name).log"
        $logWriter = [IO.StreamWriter]::new($log, $false)
        $summaries = [Collections.Generic.List[string]]::new()
        $started = [DateTimeOffset]::UtcNow
        try {
            $arguments = $check.Arguments
            # Windows PowerShell 5.1 takes a warning from cargo for an error of its own. The exit code decides.
            $ErrorActionPreference = 'Continue'
            & cargo @arguments 2>&1 | ForEach-Object {
                $line = $_.ToString()
                $logWriter.WriteLine($line)
                if ($line -match '^test result:') { $summaries.Add($line) }
                Write-Host $line
            }
            $code = $LASTEXITCODE
        } finally {
            $ErrorActionPreference = 'Stop'
            $logWriter.Dispose()
        }
        [ordered]@{
            suite = $check.Name
            exit_code = $code
            duration_seconds = [math]::Round(([DateTimeOffset]::UtcNow - $started).TotalSeconds, 2)
            summaries = $summaries.ToArray()
            log = [IO.Path]::GetFileName($log)
        }
    }
    $reportData = [ordered]@{
        finished_utc = [DateTimeOffset]::UtcNow.ToString('o')
        commit = (& git rev-parse HEAD | Select-Object -First 1)
        working_tree_changed = [bool](& git status --porcelain=v1)
        rust = (& rustc --version | Select-Object -First 1)
        windows = [Environment]::OSVersion.Version.ToString()
        ui_scope = if ($FullUi) { 'full' } else { 'workspace and feature regressions' }
        suites = @($results)
    }
    $reportData | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath $reportPath -Encoding utf8
    Write-Host "Verification report saved to $reportPath"
    if ($results | Where-Object { $_['exit_code'] -ne 0 }) { throw 'At least one test suite failed. See the saved report and logs.' }
} finally {
    Pop-Location
}
