# Velocity for Windows

<img src="../ui/assets/velocity.svg" alt="" width="72">

Velocity searches files and folders you choose. Press **Alt+Space** to show search and **Enter** to open a result.

| Build | Availability |
| --- | --- |
| [Portable Windows x64 executable](https://github.com/Abhay-coding/Velocity/releases/latest/download/Velocity-Windows-x64.exe) | Save to a writable folder and double-click to run. This build is unsigned. |
| Windows x64 installer | Local pilot. Public downloads are pending publisher signing and release verification. |
| Portable ZIP | Build it from source and extract it to a writable folder. |
| Automatic updates | Disabled. |

The installer runs per user. Windows 11 x64 is the clean-guest test target. Installed builds store settings in the user profile, outside the application files replaced by an upgrade.

## Portable ZIP

Build from a clean checkout with PowerShell 7 and the Windows x64 MSVC Rust toolchain.

```powershell
./tools/package-standalone.ps1
```

Extract the ZIP from `target` into a writable folder and run `velocity-ui.exe`. Select **Choose folder** and search by filename when the index is ready. Portable settings live beside the executable. To upgrade, close Velocity and replace the executable in that folder.

## Local installer pilot

Install Velopack CLI 1.2.161 with the .NET 8 SDK. Build the unsigned pilot for use in a disposable Windows account or VM.

```powershell
dotnet tool install --global vpk --version 1.2.161
./tools/package-installer.ps1 -LocalTest -Version 0.1.0 -OutputDirectory target/windows-pilot
```

Run `Velocity-Windows-x64-Setup.exe` from that directory. The standard-user Windows 11 VM passed setup, first search, offline upgrade, rollback and uninstall. The pilot installs as **Velocity Search Pilot** and uses a separate app ID and settings directory. `SHA256SUMS.txt` contains the hashes for the local artifacts.

To repeat the local upgrade pilot, build a second version into another directory. Copy both complete output directories, `verify-installer-pilot.ps1` and `verify-installer-artifacts.ps1` into a disposable standard-user Windows VM. Run the pilot verifier there with the two directory paths and exact versions. The pilot explicitly applies local packages while automatic updates remain disabled.

## Publisher signing

Public installer releases and automatic updates require trusted signing. The release verifier checks the timestamped publisher signature on the setup executable and on the application inside both the update package and the portable ZIP. It also compares the two application payloads.

SignPath Foundation is under evaluation. Its program requires an OSI-approved project license and an existing release in the format to be signed. Velocity's third-party notices cover bundled materials. The project still needs an owner-selected license. The portable executable is available on GitHub Releases. Confirm eligibility for installer signing separately. The Foundation also requires verifiable builds, manual signing approval, and a published signing and privacy policy. [SignPath Foundation terms](https://signpath.org/terms)

[Build from source](../README.md#get-started) · [Release notes](https://github.com/Abhay-coding/Velocity/releases) · [Phase 5 verification](benchmarks/2026-12-06-phase-5-search.md)
