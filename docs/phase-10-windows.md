# Windows integration trials

12 December 2026 · Windows x64 · [Commands and setup](usage.md#search-from-windows-and-scripts)

## Tested features

- Desktop and CLI searches returned the same ordered paths for two identical Unicode names. Opening a folder through the Explorer command scoped both searches to that folder. Clearing scope restored both results.
- On a disposable executable, the Jump List registered and was removed. The folder command survived repeat registration, handled spaces and was removed.
- With preview disabled at 150% scale, the software renderer opened the exact Arabic/Hebrew filename. One debug build took 1,837 ms to show a window.

## Regression evidence

The Windows GNU LLVM workspace run passed 85 tests with 19 ignored. Separate fixture runs passed the Windows search manifest, denied-subtree removal from counts and results, multipart RAR extraction, cross-volume verification and recycling, disk usage with hard links, concurrent content and filename search, and upright and rotated English OCR. The English/Hindi fixture failed because Windows lacks the Hindi recognizer. A second English scan after a failed language lookup previously crashed. The regression check now exercises that retry on a different worker.

The standard desktop run covered two displays, previews, tabs, independent panes, search paging, tray actions and session restoration. The 200% desktop run passed with high contrast, large text and reduced motion after the harness converted logical test sizes using the forced scale factor. It verified compact and Workspace previews, selection announcements, full path recovery and restart. The release scripts require the MSVC toolchain. This host used the existing LLVM toolchain for local validation.

```powershell
cargo test --locked --workspace --all-features --target x86_64-pc-windows-gnullvm
pwsh -NoProfile -File tools/verify-desktop-controls.ps1 -Target x86_64-pc-windows-gnullvm -Integrations -Software -Scale 1.5
pwsh -NoProfile -File tools/verify-desktop-controls.ps1 -Target x86_64-pc-windows-gnullvm -Accessibility
```

## Removable-drive results

Both catalog tests passed on 12 December. They covered reconnecting a mounted volume and simulating drive-letter reuse. Two physical removable drives were unavailable for this run.

## Unsigned x64 pilot

The `0.1.2` pilot used the optimized GNU LLVM build from `windows_integration`. The local verifier passed the setup, portable ZIP, versioned feed and checksums. The extracted portable build started with software rendering and returned the exact path of a synthetic search result through the CLI. A release-mode verification also rejected an unsigned setup even when its version, architecture, feed and hashes matched.

On 12 December, an offline standard-user Windows 11 x64 guest booted from a disposable snapshot. Installing the `0.1.0` baseline and opening its first result took 5.149 seconds in one run. The guest rejected an incomplete staged package, upgraded offline to `0.1.2` while preserving roots and the shortcut, rolled back, uninstalled, and launched the portable build. The guest was hardware accelerated and Velocity used software rendering.

## Workspace changes for the 0.12.0 pilot

- Web bookmarks adds renaming, collection removal with links retained in Inbox, list and card views, and local TOML import and export.
- The explicit paired-device command checks for a compatible KDE Connect installation. Browse hands off authorized storage to the provider. Sending requires a reachable recipient and reviewed local files.
- The optional Recycle Shot sheet accepts a pull, a swipe or keyboard aim. Its local sound effects are muted by default. The normal Recycle Bin queue records the outcome and Undo receipt.
- Temporary Search skips the installed settings directory and persistent NTFS snapshots. User-directed exports, browser launches, and filesystem changes take effect in their respective destinations.

Keep the pilot artifacts, versioned feed, and checksums together. Extract the portable archive to a writable folder and launch `velocity-ui.exe` for a manual install. Keep a copy of the settings directory before changing versions. Stop active file operations and quit Velocity before rolling back. Windows **Installed apps** removes the installer build. A portable copy can be removed after disabling its Windows integrations in Settings and quitting the app. [Build and verification instructions](measuring.md#workspace-release-check)
