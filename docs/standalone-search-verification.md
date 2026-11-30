# Standalone search verification

## M1 reference fixture

Run `pwsh -NoProfile -File tools/search-fixture.ps1` to create and clean up a disposable local fixture and test the comparison with a deliberately missing file and duplicate row. Use a local Windows volume that supports hard links and junctions.

Use `-Action Create -Directory <new-path>` to keep the fixture for desktop or provider checks. The manifest sits next to the fixture root and lists the complete in-scope relative paths and types plus six expected query result sets. With `-Action Verify -Directory <root> -Actual <results.json>`, the verifier takes a JSON array of `{ "path": "relative/path", "type": "file" }` objects and prints missing and extra rows individually. The directory type is `directory`. `-Action Everything -Directory <root> -EverythingCli <es.exe>` runs the same query cases if Everything has indexed the fixture.

The baseline UI asks for at least two characters and debounces edits by 150 ms. Files and Folders filter the returned page. The Everything adapter requests name sorting (`-s`), and the UI preserves the provider's row order. It automatically selects the first visible row. Enter opens the selection, and Ctrl+Enter opens its parent folder. This behavior was recorded from the existing source.

## Milestone evidence

| Milestone | Evidence and remaining acceptance |
| --- | --- |
| M1 · Reference results | The self-test printed the exact intentionally missing and duplicate paths. The installed Everything CLI returned `IPC unavailable`, so there is no legacy comparison for this host. |
| M2 · Folder search | The Windows manifest matched the complete native result set and all six queries, including the long path, both hard links, and excluded and junction subtrees. A desktop test selected the second of two identical Unicode filenames by keyboard. Its distinctive Beta contents appeared in Notepad. |
| M3 · Queries and pages | Tests cover AND terms, quotes, case-insensitive names, paths, `ext:`, invalid operators, count-only mode, adjacent pages, and an out-of-range offset. Ordering is by the folded name, folded full path, original parent path, and original name. Exact totals cover the published scope. The Files and Folders controls filter the displayed page. |
| M4 · Typing path | Native search reads only the snapshot. A provider test renamed a file while indexing was paused and still found the indexed name with unknown metadata. The desktop acceptance run verified that the narrow result painted during a rebuild and that obsolete results never painted after the narrow edit. See the M4 procedure and measurements below. |
| M5 · Scope and access | The Windows acceptance run passed under two distinct account SIDs. The restricted subtree stayed out of the standard observer's results and counts, and the independent root remained searchable. Tests also cover overlapping roots, exclusions, stable NTFS volume identity, and live ACL revocation and recovery. |
| M6 · NTFS snapshot | Two disposable NTFS volumes passed the exact path and type comparison against independent walks. The opt-in reader captured each volume GUID, journal ID and starting USN before enumeration. It reconciled both hard-link names under the running account's access rules. A forced reader failure returned the same scoped results through folder indexing. |
| M7 · NTFS journal | Replay catches up from the initial scan position and tails the journal while search is open. The Windows acceptance suite compares live changes with independent walks and checks that the open desktop query refreshes after directory and file renames. |
| M8 · Folder changes | `ReadDirectoryChangesW` starts before the initial walk. Small file batches update affected entries. Overflow, directory moves, access changes and reconnects use a scoped walk. A real notification overflow converged to the expected manifest. A temporary SMB root recovered changes made while disconnected, and a separate local root stayed searchable. [Microsoft directory notification documentation](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-readdirectorychangesw) |
| M9 · Persistence | Versioned per-volume snapshots and their journal cursors are saved together. A disposable-volume run verified restart, offline edits, an interrupted save, access and exclusion changes, journal wrap, corruption, and a different volume at the original drive letter. A healthy volume remained searchable during recovery. |
| M10 · Desktop controls | The unelevated Windows desktop run covered Retry, Pause, Resume, Reindex, navigation, page filters, file and folder opening, and rapid typing. Escape and closing the window hid the app. The native tray commands reopened it and quit it during indexing. The test verified Windows hotkey registration and message handling. Keyboard delivery of the global shortcut remains unverified in this session. |
| M11 · Release performance | The 26 November release runs covered both corpus sizes and met the measured budgets after tuning NTFS updates and restore. At one million entries, the final NTFS run measured 36.35 ms for the slowest query p95, 228.12 ms for the slowest change p95, and 2.996 s for warm restart. Desktop live first paint was 203.22 ms p95 with zero stale frames. Full path comparisons matched exactly. |
| M12 · Standalone release | The x64 candidate passed the locked workspace suite, package inspection and a host desktop smoke test. The native query supports extension lists and full-index file and folder filters. Clean-VM acceptance and release sign-off remain open. |

The native syntax covers the fixture and supports extension lists such as `ext:pdf;docx` and whole-index type filters such as `file: budget` and `folder: budget`. The query tests cover these filters with paging, totals, case-insensitive matching, and invalid expressions. The [native search syntax guide](../README.md#native-search-syntax) gives equivalents for common saved searches. Boolean operators, grouping, wildcards, macros, case and regex modifiers, and content or property predicates still return a clear error. The Everything adapter remains available in an opt-in comparison build.

Run the locked workspace tests and the optional desktop build check with `cargo test --locked --workspace` and `cargo check --locked -p velocity-ui --features everything`. For Windows fixture acceptance, set `VELOCITY_FIXTURE_MANIFEST` to the manifest generated by `-Action Create`, then run `cargo test --locked -p velocity-native --test search -- --ignored`. This also exercises the isolated ACL test, which applies and removes a deny rule on a temporary directory.

## Release candidate

On 30 November 2026, `tools/package-standalone.ps1` built `velocity-standalone-windows-x64-f5f1cb31d61e.zip` from revision `f5f1cb31d61effe6b91d247ce4f503a195d6653f` using Rust 1.97.1. SHA-256 `2D0BB105FAF7FE01FF4EE383B14FD684559632891B2F0153F4EFE85898A42917`. The ZIP contained exactly `velocity-ui.exe` and `config.example.toml`. The normal desktop dependency graph included `velocity-native` and excluded `velocity-everything` and `velocity-mft`. `dumpbin /dependents` on the extracted executable listed only Windows system libraries. The build linked the MSVC runtime statically. [Microsoft C++ deployment options](https://learn.microsoft.com/en-us/cpp/windows/deployment-in-visual-cpp)

The locked workspace suite passed 37 tests. The Windows fixture self-test and exact native fixture comparison passed. Clippy passed for the native and desktop crates with warnings denied, and the opt-in Everything build passed its type check.

The extracted release ran unelevated from a fresh folder with a Windows-only `PATH` and no `VELOCITY_ES_PATH`. It indexed a disposable folder, returned exactly one file for `file: ext:pdf;txt m12-release-budget`, and opened it in Notepad. After an external rename and a process restart, the old name returned zero results and the new name returned exactly one. This smoke test stopped the process directly. The separate desktop controls acceptance build passed a tray quit during indexing, along with keyboard navigation, shell opening, and index controls.

Five NTFS integration tests passed using disposable volumes. The two-volume test matched independent walks and recovered the same exact paths and types through folder fallback after a forced snapshot failure. The other tests covered live journal changes, startup catch-up, snapshot restart and recovery, and volume replacement.

The [M11 release measurements](benchmarks/2026-11-26-release-search.md) at one million entries recorded 3.977 s for initial NTFS index readiness and 2.996 s for warm restart. The slowest NTFS query and file change measured 36.35 ms and 228.12 ms p95, respectively. Folder mode's live first paint reached 203.22 ms p95 with zero stale frames. These are the M11 reference results.

**Release decision.** Keep this build as a candidate pending clean Windows x64 VM acceptance. The development host has Everything installed and runs Windows Home, which lacks Windows Sandbox support. [Microsoft Windows Sandbox requirements](https://learn.microsoft.com/en-us/windows/security/application-security/application-isolation/windows-sandbox/)

### Clean Windows acceptance

1. Use a fresh Windows x64 guest without Everything, its service, CLI, SDK, or database. Copy the candidate ZIP into the guest and verify its SHA-256 before extracting.
2. Under a standard user account, copy the sample config, set `search.roots` to a writable fixture folder, and leave `ntfs_snapshots` at its default. Create `m12-release-budget-before.txt`, launch the extracted app, confirm the root reports **Folder index**, and open the file from its exact search result.
3. Rename the fixture file in Windows, choose **Quit Velocity Search** from the tray, then relaunch. Search for both names and confirm that only the renamed file is returned.
4. On a disposable local NTFS volume in the guest, prepare a change journal and a test file. With an account that can read the journal, configure that whole volume with `ntfs_snapshots = true`. Confirm **NTFS snapshot**, change the test file, and verify the new name after a tray quit and restart. Relaunch with the same config under a standard account that lacks raw volume access and can still read the fixture. Confirm **Folder fallback** and the same exact result.
5. Record the guest Windows build, account type, package hash and observed outcomes before changing the release decision.

## M4 desktop acceptance

Run on a Windows desktop session with a local writable workspace.

```powershell
pwsh -NoProfile -File tools/typing-during-rebuild.ps1
```

The script builds Velocity in release mode with the opt-in `desktop-acceptance` feature, creates a disposable 200,000-file corpus, and launches the app with the FemtoVG renderer. The test types `report` and narrows it to `report-needle` after 35 ms while a native rebuild scans the same root. It checks every rendered frame after the narrow edit until the refreshed query settles. A trial fails if an obsolete result paints, metadata loads before the first page, or the narrow page first paints outside the rebuild window. The output reports each trial's first-paint latency and the nearest-rank p50 and p95. Adjust `-Entries` if the rebuild on your machine finishes before the first frame, and use `-Trials` to adjust the sample count.

On 21 November 2026, all 10 trials passed on the Windows reference host described below. First paint took **168.75 ms p50** and **188.92 ms p95**, including the 150 ms debounce. The expected filename painted during every rebuild and repainted after publication. The observer counted zero stale frames, the first rows showed unknown metadata, and all 21 provider page events reported zero filesystem reads in the search path. The workspace suite passed 30 tests, and Clippy passed with warnings denied for the desktop acceptance build.

First-paint samples in trial order, in milliseconds: 188.916, 166.173, 167.817, 168.582, 169.777, 169.348, 168.750, 168.695, 170.306, 172.327.

## M5 Windows account scope

Run this from a local NTFS checkout. Use an existing standard Windows test account with local sign-in rights. Enter its credentials in the local PowerShell prompt. [Microsoft secondary sign-in documentation](https://learn.microsoft.com/windows/win32/api/winbase/nf-winbase-createprocesswithlogonw)

```powershell
$observer = Get-Credential -UserName "$env:COMPUTERNAME\VelocityObserver" -Message 'Enter the existing Windows test account credentials'
./tools/verify-user-scope.ps1 -ObserverCredential $observer
```

Use the name of your existing test account in place of `VelocityObserver`. The runner probes the same fixture first as the owner and then as the observer. It verifies the SID and completion receipt for each process. The observer has read and execute access within the disposable fixture, a deny rule on the restricted subtree, and write access to the receipt. Cleanup removes the temporary fixture and its ACLs. The probe compares exact paths and types, paged and count-only totals, coverage for redundant, excluded, unavailable and denied roots, and the shared NTFS volume identity. [Microsoft ACL command documentation](https://learn.microsoft.com/windows-server/administration/windows-commands/icacls)

On 22 November 2026, the same-account harness and the two-account acceptance run both passed on the local NTFS workspace. The owner probe returned five entries and four `budget` matches. The observer probe ran under a distinct standard Windows account SID, returned three entries and two `budget` matches, and found zero matches for the restricted file. Both probes matched their complete expected path and type sets. The observer could still search the separate healthy root. Cleanup verified removal of the temporary fixture, account, and Windows profile.

## M6 two-volume NTFS acceptance

Run from the repository root in an elevated Windows PowerShell. The script creates two disposable 128 MiB virtual disks under `target`, verifies each disk identity before formatting, and detaches and deletes the images after the test. [Microsoft virtual disk mounting documentation](https://learn.microsoft.com/powershell/module/storage/mount-diskimage?view=windowsserver2025-ps)

```powershell
./tools/verify-ntfs-snapshot.ps1
```

On 23 November 2026, each volume returned 86 entries across 16 enumeration batches and matched the independent walk exactly. Both hard-link names shared a file reference and had distinct parent references. Identical relative paths stayed searchable on both volume identities. Denied, excluded and junction paths stayed outside the results and counts. Folder fallback matched the same walks after a forced snapshot failure. [Microsoft enumeration cursor documentation](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ns-winioctl-mft_enum_data_v0)

## M7 live NTFS acceptance

Run from the repository root in an elevated Windows PowerShell session on an interactive desktop. The runner uses the disposable M6 volumes. [Microsoft change journal read documentation](https://learn.microsoft.com/en-us/windows/win32/api/winioctl/ni-winioctl-fsctl_read_usn_journal)

```powershell
./tools/verify-ntfs-snapshot.ps1 -Journal -Desktop
```

The startup test renames a file during the initial scan. It then reads again from the same checkpoint twice and compares the resulting projections and cursors. The live test checks exact paths, types and counts after removing one hard link, replacing a file at the same path, moving a file between directories, renaming a directory with matching descendants, and revoking and restoring directory listing access. It also verifies that content-only changes advance the journal position without refreshing the result list. The desktop test keeps one query open and waits for the old path to disappear and the new path to appear after each rename.

On 23 November 2026, the snapshot, startup replay, live journal and desktop checks passed. The active query painted the initial result and refreshed after both renames. Both virtual disks were detached and deleted after the run. The locked workspace suite passed all 30 regular tests, and Clippy passed with warnings denied, including the desktop acceptance build.

Ordinary file events refresh the affected directories where possible. Directory moves, hard links, permission changes and ambiguous batches can require a fresh scoped directory walk. The journal cursor and searchable entries publish together. NTFS replay throughput is still part of M11.

## M8 folder overflow and network reconnect acceptance

On Windows, run the regular test to force the watcher to overflow during a burst of file creates, moves and deletes. The test observes the kernel overflow and verifies the complete published path and type manifest and exact count. [Microsoft directory notification documentation](https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-readdirectorychangesw)

```powershell
cargo test --locked -p velocity-native overflow_during_creates_moves_and_deletes_converges_to_manifest
```

Run the SMB test from an elevated Windows PowerShell with the Windows Server service running. The script creates a temporary share for synthetic data, gives the signed-in account read access, and removes the share and fixture afterward. The test connects through `localhost`. [Microsoft SMB share documentation](https://learn.microsoft.com/en-us/powershell/module/smbshare/new-smbshare)

```powershell
./tools/verify-folder-reconnect.ps1
```

On 24 November 2026, both tests passed. The SMB root became unavailable and its old results disappeared. Reconnecting recovered the changed files while the independent local root stayed ready and searchable. Restarting the provider also picked up changes made while it was stopped.

## M9 NTFS persistence and recovery acceptance

Run from the repository root in elevated Windows PowerShell. The runner creates three disposable virtual disks and a private cache under `target`. It verifies disk identities before formatting or reusing a drive letter and deletes the images afterward. [Microsoft virtual disk mounting documentation](https://learn.microsoft.com/powershell/module/storage/mount-diskimage?view=windowsserver2025-ps)

```powershell
./tools/verify-ntfs-snapshot.ps1 -Persistence
```

On 26 November 2026, each recovered index matched an independent directory walk, including its exact count. A child process exited after flushing a temporary save and before replacing the committed file. Restart kept the old file and replayed offline edits. A real NTFS journal wrap moved the first readable USN to 19,922,944, past the saved cursor of 29,744. Tests also rejected a mismatched journal ID and a damaged checksum. The healthy volume returned results while the damaged volume was still rebuilding. A third disk mounted at the original drive letter built its own snapshot under its distinct volume identity. [Microsoft journal capacity and trimming documentation](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/fsutil-usn)

Cache restores check the current directory visibility before serving results, including when the journal has no new records. Restore performance at the release corpus sizes remains part of M11.

## M10 desktop controls and error recovery acceptance

Run from the repository root in a regular Windows desktop session using standard permissions. The runner builds the desktop acceptance binary, creates synthetic files under `target`, and removes the fixture after the app exits.

```powershell
./tools/verify-desktop-controls.ps1
./tools/verify-desktop-controls.ps1 -DefaultHotkey
```

On 26 November 2026, Retry recovered a missing root and a separate provider test confirmed the healthy root's published entries stayed searchable. Pause retained the previous results. Resume refreshed the active query and found a file renamed during the pause. Reindex published a new revision. The keyboard and page-filter checks preserved result selection and opened the intended Unicode file, its containing folder, and a folder result through Windows Shell. The final narrow edit returned the expected row during rapid typing. Escape and closing the window hid the app, and Windows tray menu commands showed search, toggled the theme, and exited during an active rebuild.

Both `Ctrl+Shift+F9` and `Alt+Space` registered with Windows. The automated run posted the corresponding `WM_HOTKEY` message to the registered worker and confirmed that search reopened. Synthetic keyboard input did not deliver that message in this session. Add `-PhysicalHotkey` on an interactive desktop that accepts synthetic input to test the full keystroke path. [Microsoft hotkey registration documentation](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-registerhotkey)

## Release benchmark

The current benchmark uses one generated corpus per size for both providers and the desktop. On Windows, run `./tools/release-search-benchmark.ps1` from an elevated PowerShell to measure folder and NTFS indexing on verified disposable volumes. Run `./tools/release-search-benchmark.ps1 -FolderOnly` under standard permissions to measure folder search on the host drive. The runner writes raw results under `target/m11-results-*`. [26 November 2026 release benchmark](benchmarks/2026-11-26-release-search.md)

### 20 November 2026 folder baseline

Run from the repository root on Windows. Use a writable local volume with room for the disposable corpus.

```powershell
New-Item -ItemType Directory -Force target | Out-Null
$corpusPath = (Resolve-Path target).Path
cargo run --locked --release -p velocity-native --example search_bench -- $corpusPath 100000
cargo run --locked --release -p velocity-native --example search_bench -- $corpusPath 1000000
```

Reference host used on 20 November 2026, India time. Windows 26H2 build `26300.9974`, Intel Core i7-13650HX with 20 logical processors, and an NTFS volume on a WD PC SN560 NVMe SSD. The synthetic corpus contains real empty files and directories. The provider returns up to 100 rows including an exact count, with metadata lookup disabled. Each query class uses five warm-ups and 100 repetitions. Change measurements use three trials per operation. The initial folder build starts with an empty Velocity index after corpus generation. The OS disk cache may still contain the generated directory entries.

| Measurement | 100,000 entries | 1,000,000 entries |
| --- | ---: | ---: |
| Common substring, p50 / p95 ms | 1.86 / 2.63 | 28.99 / 37.51 |
| Rare substring, p50 / p95 ms | 1.71 / 2.24 | 26.61 / 29.32 |
| No matches, p50 / p95 ms | 1.74 / 2.79 | 21.27 / 31.30 |
| Quoted phrase, p50 / p95 ms | 1.73 / 2.09 | 20.93 / 31.26 |
| Path term, p50 / p95 ms | 2.07 / 2.52 | 27.88 / 46.45 |
| Extension and term, p50 / p95 ms | 1.47 / 1.85 | 17.21 / 26.52 |
| File creation, p50 / p95 ms | 93.30 / 101.69 | 227.83 / 259.28 |
| File move and rename, p50 / p95 ms | 110.56 / 132.92 | 248.15 / 255.12 |
| File deletion, p50 / p95 ms | 105.50 / 106.14 | 225.07 / 240.53 |
| Initial folder build | 256 ms | 2,612 ms |
| Warm folder restart and rescan | 210 ms | 2,512 ms |
| Working set after initial build | 40.6 MiB | 351.4 MiB |
| Peak working set through initial build | 40.6 MiB | 351.4 MiB |
| Private bytes after initial build | 38.4 MiB | 358.9 MiB |

All six provider query classes met the 50 ms p95 target at one million entries. The sampled ordinary file changes met the 1 second target. Both full-corpus comparisons found zero missing, stale, duplicate or out-of-scope paths after catch-up. The initial runs that rescanned whole roots after every notification took several seconds to show file changes at one million entries. The final run used bounded file updates and fell back to a scoped walk for directory or access changes.

[Raw 100,000-entry measurements](benchmarks/2026-11-20-folder-100000.txt) · [Raw 1,000,000-entry measurements](benchmarks/2026-11-20-folder-1000000.txt)
