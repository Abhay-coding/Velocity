# Velocity for Windows

<img src="../ui/assets/velocity.svg" alt="" width="72">

Velocity searches files and folders you choose. Press **Alt+Space** to show search and **Enter** to open a result.

| Build | Availability |
| --- | --- |
| [Portable Windows x64 executable](https://github.com/Abhay-coding/Velocity/releases/latest/download/Velocity-Windows-x64.exe) | Save to a writable folder and double-click to run. This build is unsigned. |
| Windows x64 installer | Local pilot only. The installer is unsigned. |
| Portable ZIP | Build it from source and extract it to a writable folder. |
| Automatic updates | Disabled. |

The installer runs per user. Windows 11 x64 is the clean-guest test target. Installed builds store settings in the user profile, outside the application files replaced by an upgrade.

## Updating

Download the new version and open it from wherever it was saved. When Velocity is already on this PC, a window asks what to do:

- **Update** closes the old Velocity, puts the new version in its place and opens it. Settings, tabs and icons stay. If files are still being copied, the update waits. Version 0.12.0 and older cannot be closed this way: right-click the Velocity icon near the clock and choose **Quit**, and the update goes on.
- **Keep both** starts the new file as a second Velocity with settings of its own. It does not ask again.
- **Cancel** changes nothing.

Velocity finds the earlier copy through the Start menu or desktop icon that it made, or in the folder of the new file. If you removed both icons and the copy is in another folder, replace the executable by hand. The same version or an older download never replaces a newer one. Nothing is downloaded by Velocity itself. The downloaded file stays where it is, and you can delete it after the update.

## Portable ZIP

Build from a clean checkout with PowerShell 7 and the Windows x64 MSVC Rust toolchain.

```powershell
./tools/package-standalone.ps1
```

Extract the ZIP from `target` into a writable folder and run `velocity-ui.exe`. Velocity indexes the built-in drives by itself. Search by filename while it does; more results appear as each drive is ready. Portable settings live beside the executable. To upgrade, see [Updating](#updating).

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


[Build from source](../README.md#build-from-source) · [Release notes](https://github.com/Abhay-coding/Velocity/releases) · [Phase 5 verification](benchmarks/2026-12-06-phase-5-search.md)
