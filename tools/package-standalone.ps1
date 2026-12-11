$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$target = Join-Path $repo 'target'

Push-Location -LiteralPath $repo
try {
    $compiler = rustc -vV
    if ($LASTEXITCODE -ne 0 -or $compiler -notcontains 'host: x86_64-pc-windows-msvc') {
        throw 'Use the x64 Windows MSVC Rust toolchain to build this package.'
    }

    $revision = git rev-parse --short=12 HEAD
    if ($LASTEXITCODE -ne 0) { throw 'Could not read the package revision.' }
    $changes = git status --porcelain --untracked-files=normal
    if ($LASTEXITCODE -ne 0 -or $changes) { throw 'Commit the package source before building.' }

    $graph = cargo tree --locked -p velocity-ui --no-default-features --edges normal --prefix none
    if ($LASTEXITCODE -ne 0) { throw 'Could not read the default dependency graph.' }
    if (!($graph -match '^velocity-native\s') -or ($graph -match '^velocity-(everything|mft)\s')) {
        throw 'The standalone dependency graph must contain only the native search provider.'
    }

    cargo rustc --release --locked --no-default-features --target-dir $target -p velocity-ui --bin velocity-ui -- -C target-feature=+crt-static
    if ($LASTEXITCODE -ne 0) { throw 'Standalone release build failed.' }

    $files = @((Join-Path $target 'release/velocity-ui.exe'), (Join-Path $repo 'docs/config.example.toml'))
    $archive = Join-Path $target "velocity-standalone-windows-x64-$revision.zip"
    Compress-Archive -LiteralPath $files -DestinationPath $archive -Force
    Get-FileHash -LiteralPath $archive -Algorithm SHA256
} finally {
    Pop-Location
}
