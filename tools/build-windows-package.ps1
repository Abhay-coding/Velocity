param(
    [Parameter(Mandatory)][string]$TargetDirectory
)

$ErrorActionPreference = 'Stop'
$target = 'x86_64-pc-windows-msvc'
$encoded = [Environment]::GetEnvironmentVariable('CARGO_ENCODED_RUSTFLAGS')
$separator = [char]0x1f
$flags = if ($null -ne $encoded) {
    $encoded -split $separator
} else {
    $env:RUSTFLAGS -split ' +' | Where-Object { $_ }
}
try {
    # Apply the same runtime selection to Rust and native dependencies.
    # An explicit target keeps the flags off host tools and proc macros.
    $env:CARGO_ENCODED_RUSTFLAGS = (@($flags | Where-Object { $_ }) + '-Ctarget-feature=+crt-static') -join $separator
    cargo build --release --locked --no-default-features --target $target --target-dir $TargetDirectory -p velocity-ui --bin velocity-ui | Out-Host
    if ($LASTEXITCODE) { throw 'Standalone release build failed.' }
    $executable = Join-Path $TargetDirectory "$target/release/velocity-ui.exe"
    (Resolve-Path -LiteralPath $executable).Path
} finally {
    if ($null -eq $encoded) {
        Remove-Item Env:CARGO_ENCODED_RUSTFLAGS
    } else {
        $env:CARGO_ENCODED_RUSTFLAGS = $encoded
    }
}
