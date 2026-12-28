param(
    [Parameter(Mandatory, Position = 0)][string]$Archive,
    [string]$Executable = (Join-Path $PSScriptRoot '../target/x86_64-pc-windows-msvc/release/velocity-ui.exe'),
    [string]$Configuration = (Join-Path $PSScriptRoot '../docs/config.example.toml')
)

$ErrorActionPreference = 'Stop'
$archivePath = (Resolve-Path -LiteralPath $Archive).Path
$zip = [IO.Compression.ZipFile]::OpenRead($archivePath)
try {
    $names = @($zip.Entries.FullName | Sort-Object)
    if ($names.Count -ne 2 -or $names[0] -cne 'config.example.toml' -or $names[1] -cne 'velocity-ui.exe') {
        throw 'The portable ZIP must contain only velocity-ui.exe and config.example.toml at its root.'
    }

    foreach ($item in @{ 'velocity-ui.exe' = $Executable; 'config.example.toml' = $Configuration }.GetEnumerator()) {
        $stream = $zip.GetEntry($item.Key).Open()
        try {
            $actual = (Get-FileHash -InputStream $stream -Algorithm SHA256).Hash
            $expected = (Get-FileHash -LiteralPath $item.Value -Algorithm SHA256).Hash
            if ($actual -ne $expected) { throw "ZIP entry differs from its source file: $($item.Key)" }
        } finally {
            $stream.Dispose()
        }
    }
} finally {
    $zip.Dispose()
}

$reader = [IO.BinaryReader]::new([IO.File]::OpenRead((Resolve-Path -LiteralPath $Executable).Path))
try {
    if ($reader.ReadUInt16() -ne 0x5a4d) { throw 'The executable is missing the DOS header.' }
    $reader.BaseStream.Position = 0x3c
    $reader.BaseStream.Position = $reader.ReadUInt32()
    if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) {
        throw 'The executable is missing its Windows x64 PE header.'
    }
    $reader.BaseStream.Position += 14
    $optionalHeaderSize = $reader.ReadUInt16()
    $reader.BaseStream.Position += 2
    $optionalHeader = $reader.BaseStream.Position
    if ($optionalHeaderSize -lt 70 -or $reader.ReadUInt16() -ne 0x20b) { throw 'Invalid PE32+ optional header.' }
    $reader.BaseStream.Position = $optionalHeader + 68
    if ($reader.ReadUInt16() -ne 2) { throw 'The portable app must use the Windows GUI subsystem.' }
} finally {
    $reader.Dispose()
}

$hash = (Get-FileHash -LiteralPath $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
"$hash  $([IO.Path]::GetFileName($archivePath))" | Set-Content -LiteralPath "$archivePath.sha256" -Encoding ascii
"Verified $archivePath ($hash)"
