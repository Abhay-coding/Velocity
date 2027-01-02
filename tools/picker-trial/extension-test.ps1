param([switch]$ExistingChrome)
$ErrorActionPreference = 'Stop'
Push-Location (Join-Path $PSScriptRoot '../..')
$key = 'HKCU:\Software\Google\Chrome\NativeMessagingHosts\com.velocity.workspace_trial'
$created = $false
try {
    if (Test-Path -LiteralPath $key) {throw 'Trial host already registered'}
    if (!(Test-Path -LiteralPath 'target/debug/velocity-ui.exe')) {throw 'Build the desktop acceptance executable first'}
    node -e "require('./tools/picker-trial/workspace.cjs').prepare()"
    if ($LASTEXITCODE) {throw 'Unable to prepare test folder'}
    $manifest = [ordered]@{
        name = 'com.velocity.workspace_trial'
        description = 'Velocity isolated picker test'
        path = (Resolve-Path 'target/debug/velocity-ui.exe').Path
        type = 'stdio'
        allowed_origins = @('chrome-extension://ikafchiopelneckjgdlpmeollabnabcl/')
    }
    $file = Join-Path $PWD 'target/verification/velocity-test-host.json'
    $manifest | ConvertTo-Json | Set-Content -LiteralPath $file -Encoding ascii
    New-Item -Path $key -Value $file | Out-Null
    $created = $true
    if ($ExistingChrome) {
        Write-Host 'Load unpacked in Chrome using this directory'
        Write-Host (Resolve-Path 'tools/picker-trial/extension').Path
        Write-Host 'Use a trusted test site only. Picking a file shares its contents with that site.'
        Read-Host 'Remove the test extension first, then press Enter to unregister the host' | Out-Null
    } else {
        node tools/picker-trial/extension-test.cjs
        if ($LASTEXITCODE) {throw 'Extension test failed'}
    }
} finally {
    if ($created -and (Get-Item -LiteralPath $key).GetValue('') -eq $file) {
        Remove-Item -LiteralPath $key
    }
    Pop-Location
}
