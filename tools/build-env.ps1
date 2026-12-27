# Selects the Rust toolchain and linker for this PowerShell session only. Load it with a leading dot:
#   . ./tools/build-env.ps1            the supported release toolchain (gnullvm with llvm-mingw)
#   . ./tools/build-env.ps1 -Msvc      Microsoft C++, for supplementary builds
#   . ./tools/build-env.ps1 -Release   adds the flags of a published build
# Nothing is written to the registry, the user profile or the machine PATH.
param(
    [switch]$Msvc,
    [switch]$Release,
    [string]$Llvm = $env:VELOCITY_LLVM_MINGW
)

# A block of its own keeps every variable here out of the session that loads this.
& {
    $ErrorActionPreference = 'Stop'
    $velocityRepo = Split-Path -Parent $PSScriptRoot
    $velocityRust = '1.100.1'
    $velocityLlvm = 'llvm-mingw-20261202-ucrt-x86_64'

    # Leftovers of an earlier load or of the caller would change the build without being noticed.
    foreach ($name in 'RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS', 'CARGO_BUILD_TARGET', 'CARGO_PROFILE_RELEASE_STRIP',
        'CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER', 'CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER') {
        Remove-Item -LiteralPath "env:$name" -ErrorAction SilentlyContinue
    }

    if ($Msvc) {
        # Without Visual Studio, rustc runs whichever link.exe comes first in PATH. With Git's tools there it is
        # the Unix tool that makes hard links, so a missing installation has to stop here.
        $env:RUSTUP_TOOLCHAIN = "$velocityRust-x86_64-pc-windows-msvc"
        $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
        if (!(Test-Path -LiteralPath $vswhere)) {
            throw 'Visual Studio Build Tools are not installed (no vswhere.exe). Install the C++ x64 tools and a Windows SDK, or leave out -Msvc.'
        }
        $studio = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        if (!$studio) { throw 'Visual Studio is installed without the C++ x64 build tools.' }
        $linker = Get-ChildItem -Path (Join-Path $studio 'VC/Tools/MSVC/*/bin/Hostx64/x64/link.exe') | Sort-Object FullName | Select-Object -Last 1
        if (!$linker) { throw "No Microsoft link.exe was found under $studio." }
        $kernel = Get-ChildItem -Path (Join-Path ${env:ProgramFiles(x86)} 'Windows Kits/10/Lib/*/um/x64/kernel32.lib') -ErrorAction SilentlyContinue
        if (!$kernel) { throw 'The Windows SDK libraries are not installed.' }
        $env:CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER = $linker.FullName
        $velocityLinker = $linker.FullName
    } else {
        $env:RUSTUP_TOOLCHAIN = 'stable-x86_64-pc-windows-gnullvm'
        if (!$Llvm) {
            # All worktrees of this repository can share one copy.
            $trees = git -C $velocityRepo worktree list --porcelain | Where-Object { $_ -like 'worktree *' } | ForEach-Object { $_.Substring(9) }
            $Llvm = $trees | ForEach-Object { Join-Path $_ "target/phase9-llvm/$velocityLlvm" } |
                Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
        }
        if (!$Llvm) { throw "Unpack $velocityLlvm and set VELOCITY_LLVM_MINGW to its folder." }
        $velocityLinker = Join-Path $Llvm 'bin/x86_64-w64-mingw32-clang.exe'
        if (!(Test-Path -LiteralPath $velocityLinker)) { throw "No clang linker at $velocityLinker." }
        $velocityLinker = (Resolve-Path -LiteralPath $velocityLinker).Path
        $bin = Split-Path -Parent $velocityLinker
        if (($env:Path -split ';')[0] -ne $bin) { $env:Path = "$bin;$env:Path" }
        $env:CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER = $velocityLinker
    }

    $velocityCompiler = rustc -vV
    if ($LASTEXITCODE) { throw "The Rust toolchain $env:RUSTUP_TOOLCHAIN is not installed." }
    if ($velocityCompiler -notcontains "release: $velocityRust") {
        throw "Measurements need Rust $velocityRust. $env:RUSTUP_TOOLCHAIN is $($velocityCompiler[0])."
    }

    if ($Release) {
        # The remaps keep user names and folders out of the executable.
        $cargoHome = if ($env:CARGO_HOME) { $env:CARGO_HOME } else { Join-Path $env:USERPROFILE '.cargo' }
        $env:CARGO_PROFILE_RELEASE_STRIP = 'symbols'
        $env:CARGO_ENCODED_RUSTFLAGS = @(
            '-Ctarget-feature=+crt-static'
            "--remap-path-prefix=$cargoHome=cargo"
            "--remap-path-prefix=$velocityRepo=velocity"
        ) -join [char]0x1f
    }

    "$($velocityCompiler[0]) on $env:RUSTUP_TOOLCHAIN"
    "linker $velocityLinker"
}
