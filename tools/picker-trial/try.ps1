# Runs the isolated picker demo without changing installed Chrome or Codex settings.
param(
    [ValidateSet('Chrome','Codex')][string]$HostApp = 'Chrome',
    [switch]$Build,
    [string]$Site,
    [string]$Folder
)
$ErrorActionPreference = 'Stop'
if ($Site -and $HostApp -ne 'Chrome') { throw 'Site is only supported for Chrome.' }
if ($Folder -and !$Site) { throw 'Choose a site before supplying an upload folder.' }
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
Push-Location -LiteralPath $repo
try {
    if ($Build -or !(Test-Path -LiteralPath 'target/debug/velocity-ui.exe')) {
        . ./tools/build-env.ps1
        $env:CARGO_PROFILE_DEV_DEBUG = '0'
        cargo build --locked -p velocity-ui --features desktop-acceptance
        if ($LASTEXITCODE) {throw 'Acceptance build failed.'}
    }
    if ($HostApp -eq 'Codex') {
        node tools/picker-trial/test-codex.cjs --manual
    } else {
        $bundled = Join-Path $env:USERPROFILE '.cache/codex-runtimes/codex-primary-runtime/dependencies/node/node_modules'
        if (Test-Path -LiteralPath (Join-Path $bundled 'playwright/package.json')) {
            $env:NODE_PATH = $bundled
        }
        $options = @('--manual')
        if ($Site) { $options += $Site }
        if ($Folder) { $options += (Resolve-Path -LiteralPath $Folder).Path }
        node tools/picker-trial/chrome.cjs @options
    }
    if ($LASTEXITCODE) { throw 'The picker trial failed.' }
} finally {
    Pop-Location
}
