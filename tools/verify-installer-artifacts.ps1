param(
    [Parameter(Mandatory)][string]$Directory,
    [Parameter(Mandatory)][ValidatePattern('^\d+\.\d+\.\d+$')][string]$Version,
    [switch]$LocalTest,
    [string]$SignerSubject
)
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath $Directory).Path
$build = Get-Content -LiteralPath (Join-Path $root 'build.json') -Raw | ConvertFrom-Json
$channel = if ($LocalTest) { 'pilot' } else { 'stable' }
$id = if ($LocalTest) { 'VelocitySearchPilot' } else { 'VelocitySearch' }
if ($build.version -cne $Version -or $build.architecture -cne 'x64' -or $build.channel -cne $channel -or $build.unsignedPilot -ne $LocalTest.IsPresent) {
    throw 'Unexpected installer build metadata.'
}
if (!$LocalTest -and !$SignerSubject) { throw 'Set the expected signed publisher subject.' }

$setup = 'Velocity-Windows-x64-Setup.exe'
$portable = 'Velocity-Windows-x64-Portable.zip'
$feedName = "releases.$channel.json"
$feed = Get-Content -LiteralPath (Join-Path $root $feedName) -Raw | ConvertFrom-Json
$release = @($feed.Assets | Where-Object { $_.Type -eq 'Full' -and $_.Version -ceq $Version -and $_.PackageId -ceq $id })
if ($release.Count -ne 1 -or $release[0].FileName -cnotmatch '^[\w.-]+-full\.nupkg$') { throw 'The update feed has no matching full package.' }
$packageName = $release[0].FileName
$hashes = @{}
foreach ($line in Get-Content -LiteralPath (Join-Path $root 'SHA256SUMS.txt')) {
    $match = [regex]::Match($line, '^(?<hash>[a-f0-9]{64})  (?<name>[\w.-]+)$')
    if (!$match.Success -or $hashes.ContainsKey($match.Groups['name'].Value)) { throw 'Invalid checksum entry.' }
    $hashes[$match.Groups['name'].Value] = $match.Groups['hash'].Value
}
foreach ($name in $setup,$portable,$feedName,$packageName) {
    $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath (Join-Path $root $name)).Hash
    if ($hash -ne $hashes[$name]) { throw "SHA-256 mismatch for $name." }
}
if ($release[0].SHA256 -ne $hashes[$packageName]) { throw 'The feed hash does not match the full package.' }
$setupPath = Join-Path $root $setup
$stream = [IO.File]::OpenRead($setupPath)
$reader = [IO.BinaryReader]::new($stream)
try {
    if ($reader.ReadUInt16() -ne 0x5a4d) { throw 'Invalid setup DOS header.' }
    $stream.Position = 0x3c
    $stream.Position = $reader.ReadUInt32()
    if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) { throw 'Setup is not a Windows x64 executable.' }
} finally { $reader.Dispose() }
if (!$LocalTest) {
    $signature = Get-AuthenticodeSignature -LiteralPath $setupPath
    if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -cne $SignerSubject) {
        throw 'The installer publisher did not pass Authenticode verification.'
    }
}
"Verified $channel $Version x64 installer, portable archive, versioned feed and checksums"
