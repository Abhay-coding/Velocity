# Windows integration trials

12 December 2026 · Windows x64 · [Commands and setup](usage.md#search-from-windows-and-scripts)

## Decisions

| Step | Decision and evidence |
| --- | --- |
| 10.1 | **Keep** native JSON search and scoped folder opening. Two identical Unicode names in different directories produced the same ordered paths in the desktop and CLI. Opening the first folder through the Explorer command narrowed both to one path. Clearing scope restored both. The CLI contacts the existing provider over a local named pipe scoped to the executable path and Windows logon. It returned an error with the desktop closed. |
| 10.2 | **Keep as opt-in** the folder menu and static Jump List. On a disposable executable the Jump List registered and was removed. The Explorer command survived repeat registration, quoted a path with spaces correctly and was removed. Workspace supports drive roots, environment paths, named Places, Windows Terminal, PowerShell and Notepad. Verify actual taskbar launches and uninstall cleanup in a clean VM before installer integration. **Defer** intercepting Space, Win+E, folder defaults and other applications’ file dialogs until there is demand and a tested way to restore prior behavior. |
| 10.3 | **Keep** Windows light/dark tracking in system mode, the existing accent option and software rendering. With preview disabled at 150% scale, the software renderer opened the exact Arabic/Hebrew filename. One debug run observed a window after 1,837 ms. The executable was 887,195,136 bytes including debug information. This measures process launch to a visible window handle. Release startup, installed footprint, automatic GPU fallback, translated UI, Narrator and the signed architecture matrix still need qualification. |
| 10.4 | **Defer** FTP, paired LAN transfers, a download client and third-party add-ons. The existing local job checks cover verification and recovery. They provide no evidence of demand for a network service. Revisit with a specific transfer workflow, two Windows peers, an explicit destination, a disconnect/resume fixture and a verified add-on identity and removal path. |
| 10.5 | **Defer** Explorer replacement experiments. The current glass design runs inside Velocity. A dock, taskbar, Start surface or desktop replacement needs a participant task that the existing hotkey and Workspace cannot cover, plus recovery testing in an isolated Windows session. |

## Regression evidence

The Windows GNU LLVM workspace run passed 85 tests with 19 ignored. Separate fixture runs passed the Windows search manifest, denied-subtree removal from counts and results, multipart RAR extraction, cross-volume verification and recycling, disk usage with hard links, concurrent content and filename search, and upright and rotated English OCR. The English/Hindi fixture failed because Windows lacks the Hindi recognizer. A second English scan after a failed language lookup previously crashed. The regression check now exercises that retry on a different worker.

The standard desktop run covered two displays, previews, tabs, independent panes, search paging, tray actions and session restoration. The 200% desktop run passed with high contrast, large text and reduced motion after the harness converted logical test sizes using the forced scale factor. It verified compact and Workspace previews, selection announcements, full path recovery and restart. The release scripts require the MSVC toolchain. This host used the existing LLVM toolchain for local validation.

```powershell
cargo test --locked --workspace --all-features --target x86_64-pc-windows-gnullvm
pwsh -NoProfile -File tools/verify-desktop-controls.ps1 -Target x86_64-pc-windows-gnullvm -Integrations -Software -Scale 1.5
pwsh -NoProfile -File tools/verify-desktop-controls.ps1 -Target x86_64-pc-windows-gnullvm -Accessibility
```

## Earlier gates

- **Phases 1–4** — [Baseline and latency](benchmarks/2026-12-03-phases-1-and-2.md), [setup](benchmarks/2026-12-04-phase-3-setup.md) and the roadmap’s discovery tasks still call for sustained live-update measurements, user task comparisons and manual assistive-technology testing.
- **Phase 5** — [Index and delivery trials](benchmarks/2026-12-06-phase-5-search.md) include the unsigned installer pilot. Public releases and automatic updates require verified signing and upgrade, rollback and uninstall checks. Battery energy measurements are outstanding.
- **Phases 6–7** — [Compact preview](benchmarks/2026-12-07-phase-6-preview.md) and [Workspace](benchmarks/2026-12-07-phase-7-workspace.md) have local fixtures. The comparison with Explorer and RustyFiles needs participants and a real network share.
- **Phases 8–9** — [File tools](phase-8-file-tools.md) keep Downloads in the reminder pilot until users have evaluated accidental choices. [Discovery](phase-9-content-discovery.md) needs two physical removable drives, bilingual OCR and project-document trials.

## Participant and removable-drive qualification

The [participant study kit](windows-participant-study.md) defines recruitment, comparable fixtures, app order, moderator prompts and the results sheet. The study awaits participants.

Both catalog tests passed on 12 December. They covered reconnecting a mounted volume and simulating drive-letter reuse. Two physical removable drives were unavailable for this run.

For physical drive qualification, use two spare USB volumes. Record their distinct volume IDs and put a file with the same name but different text in a fresh test folder on each. Catalog the first folder in **Find in files → Drive catalog**. Eject the first drive. Connect the second using the original letter in a disposable test account and check that the first result remains offline and cannot open the second drive's file. Reconnect the first drive under another letter, choose **Search**, and verify Enter opens the first drive's file. Clear the catalog, restart Velocity, and verify the catalog stays empty. Record both original and reassigned letters and the actual open outcomes.

## Unsigned x64 pilot

The `0.1.2` pilot used the optimized GNU LLVM build from `windows_integration`. The local verifier passed the setup, portable ZIP, versioned feed and checksums. The extracted portable build started with software rendering and returned the exact path of a synthetic search result through the CLI. A release-mode verification also rejected an unsigned setup even when its version, architecture, feed and hashes matched.

On 12 December, an offline standard-user Windows 11 x64 guest booted from a disposable snapshot. Installing the `0.1.0` baseline and opening its first result took 5.149 seconds in one run. The guest rejected an incomplete staged package, upgraded offline to `0.1.2` while preserving roots and the shortcut, rolled back, uninstalled, and launched the portable build. The guest was hardware accelerated and Velocity used software rendering. The signed MSVC release, download discovery, and signed update channel still need qualification.
