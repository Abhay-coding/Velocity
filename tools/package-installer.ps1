#Requires -Version 7.0
param(
    [Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version,
    [string]$Vpk = 'vpk',
    [string]$OutputDirectory = 'target/windows-installer',
    [switch]$LocalTest,
    [string]$PilotExecutable,
    [string]$SignParams,
    [string]$SignerSubject
)
$ErrorActionPreference = 'Stop'
if ($LocalTest) {
    if ($SignParams -or $SignerSubject) { throw 'The local unsigned pilot uses a separate app ID and channel.' }
} elseif (!$SignParams -or !$SignerSubject) {
    throw 'Supply trusted signing parameters and the expected publisher subject to build a release installer.'
}
if ($PilotExecutable -and !$LocalTest) { throw 'A supplied executable is available only on the unsigned pilot channel.' }

$repo = Split-Path -Parent $PSScriptRoot
$output = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
if (Test-Path -LiteralPath $output) { throw 'Use a new output directory for each build.' }
$entryPoint = @()
if ([IO.Path]::GetExtension($Vpk) -ieq '.dll') {
    $entryPoint = @((Resolve-Path -LiteralPath $Vpk).Path)
    $tool = (Get-Command dotnet -CommandType Application | Select-Object -First 1).Source
} else {
    $tool = (Get-Command $Vpk -CommandType Application | Select-Object -First 1).Source
}
Push-Location -LiteralPath $repo
try {
    if (!$PilotExecutable -and (rustc -vV) -notcontains 'host: x86_64-pc-windows-msvc') { throw 'Use the Windows x64 MSVC Rust toolchain.' }
    if (!$LocalTest) {
        $metadata = cargo metadata --locked --no-deps --format-version 1
        if ($LASTEXITCODE) { throw 'Could not read the application version.' }
        $app = ($metadata | ConvertFrom-Json).packages | Where-Object Name -CEQ 'velocity-ui'
        if ($app.version -cne $Version) { throw 'The release installer version must match the application version.' }
    }
    $executable = if ($PilotExecutable) {
        $path = (Resolve-Path -LiteralPath $PilotExecutable).Path
        if ([IO.Path]::GetFileName($path) -cne 'velocity-ui.exe' -or !(Test-Path -LiteralPath $path -PathType Leaf)) {
            throw 'Use a built velocity-ui.exe for the pilot.'
        }
        $path
    } else {
        & "$PSScriptRoot/build-windows-package.ps1" -TargetDirectory (Join-Path $repo 'target')
    }
    $target = (Resolve-Path -LiteralPath target).Path
    $stage = Join-Path $target ('velocity-installer-' + [guid]::NewGuid().ToString('N'))
    $null = New-Item -ItemType Directory -Path $stage
    try {
        Copy-Item -LiteralPath $executable,docs/config.example.toml -Destination $stage
        $id = if ($LocalTest) { 'VelocitySearchPilot' } else { 'VelocitySearch' }
        $channel = if ($LocalTest) { 'pilot' } else { 'stable' }
        $title = if ($LocalTest) { 'Velocity Search Pilot' } else { 'Velocity Search' }
        $arguments = @('--legacyConsole', '--skip-updates', 'pack', '--packId', $id, '--packVersion', $Version, '--packDir', $stage,
            '--mainExe', 'velocity-ui.exe', '--packTitle', $title, '--channel', $channel,
            '--icon', (Join-Path $repo 'ui/assets/velocity.ico'),
            '--outputDir', $output, '--runtime', 'win-x64')
        if (!$LocalTest) { $arguments += @('--signParams', $SignParams) }
        & $tool @entryPoint @arguments
        if ($LASTEXITCODE) { throw 'Velopack did not produce an installer.' }
        $setup = @(Get-ChildItem -LiteralPath $output -File -Filter '*Setup.exe')
        $package = @(Get-ChildItem -LiteralPath $output -File -Filter '*-full.nupkg')
        if ($setup.Count -ne 1 -or $package.Count -ne 1) { throw 'Expected a setup executable and a full package.' }
        $stableName = Join-Path $output 'Velocity-Windows-x64-Setup.exe'
        Move-Item -LiteralPath $setup[0].FullName -Destination $stableName
        $portable = Join-Path $output 'Velocity-Windows-x64-Portable.zip'
        if (!$LocalTest) {
            $signature = Get-AuthenticodeSignature -LiteralPath $stableName
            if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -cne $SignerSubject) {
                throw 'The setup executable did not pass publisher verification.'
            }
            # Velopack signs staged binaries before embedding them. Extract the
            # exact signed executable for the conventional portable ZIP.
            $archive = [IO.Compression.ZipFile]::OpenRead($package[0].FullName)
            try {
                $entry = @($archive.Entries | Where-Object FullName -EQ 'lib/app/velocity-ui.exe')
                if ($entry.Count -ne 1) { throw 'The full package is missing the main executable.' }
                [IO.Compression.ZipFileExtensions]::ExtractToFile($entry[0], (Join-Path $stage 'velocity-ui.exe'), $true)
            } finally { $archive.Dispose() }
            $main = Get-AuthenticodeSignature -LiteralPath (Join-Path $stage 'velocity-ui.exe')
            if ($main.Status -ne 'Valid' -or $main.SignerCertificate.Subject -cne $SignerSubject) {
                throw 'The main executable did not pass publisher verification.'
            }
        }
        Compress-Archive -LiteralPath (Join-Path $stage 'velocity-ui.exe'),(Join-Path $stage 'config.example.toml') -DestinationPath $portable
        $assets = @($stableName, $portable, $package[0].FullName, (Join-Path $output "releases.$channel.json"))
        $checksums = $assets | ForEach-Object {
            $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $_).Hash.ToLowerInvariant()
            "$hash  $([IO.Path]::GetFileName($_))"
        }
        $checksums | Set-Content -LiteralPath (Join-Path $output 'SHA256SUMS.txt') -Encoding ascii
        [ordered]@{ version = $Version; channel = $channel; architecture = 'x64'; unsignedPilot = $LocalTest.IsPresent } |
            ConvertTo-Json | Set-Content -LiteralPath (Join-Path $output 'build.json') -Encoding utf8
        "Built $channel artifacts in $output"
    } finally {
        $resolved = (Resolve-Path -LiteralPath $stage).Path
        if ($resolved -ine $stage -or [IO.Path]::GetDirectoryName($resolved) -ine $target) {
            throw 'Unexpected installer staging directory.'
        }
        Remove-Item -LiteralPath $resolved -Recurse -Force
    }
} finally {
    Pop-Location
}
