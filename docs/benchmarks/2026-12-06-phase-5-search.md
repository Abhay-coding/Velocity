# Phase 5 search performance

Windows release benchmarks on 6 December 2026 used the same synthetic folder corpus of one million entries, with 100 rows per page and metadata disabled. The folder comparison uses the Phase 4 head `d1bd785` as its baseline. Desktop timings use the same Phase 5 executable with the early page enabled and disabled, alternating the order. Times are in milliseconds unless noted.

## 5.1 Return the page before the count

| Desktop result | Combined p50 | Early page p50 | Combined p95 | Early page p95 |
| --- | ---: | ---: | ---: | ---: |
| First painted rows | 89.6 | 54.3 | 126.8 | 55.9 |
| Exact count painted | 89.6 | 87.3 | 126.8 | 110.9 |

Twelve paired desktop trials completed. Across 40 paired provider trials, first-page p95 went from 29.3 ms to 44 µs. Exact-count p95 was 30.4 ms in the early-page mode. The UI test superseded a broad page with a new query and verified the new count and rows survived. The provider test compared the early page, exact total and next page against the combined search on the same revision.

Keep early rows for native searches that can stream exact matches in order. A count update preserves the rendered rows and selection. Paging resumes once the exact count arrives.

## 5.2 Reuse narrowed results

Forty paired trials searched `budget-report-0001` after a simple or quoted seed. The already-narrowed search took 0.49 ms p95, compared with 25.82 ms on the full snapshot. Windows thread CPU time measured 31.25 ms p95 for the full scan. The narrowed samples were below the timer's measurement granularity. The seed cached 39,952 bytes of candidate IDs. The maximum ID payload is 256 KiB per provider.

The replay covered extending a term, backspace, a longer pasted term, changed type and extension filters, and a rename. It compared pages and totals with a separate index on the same fixture. Keep the bounded candidate cache for simple name extensions with matching scope, result type and revision.

## 5.3 Reduce memory per entry

| Folder index measurement | Phase 4 | Phase 5 |
| --- | ---: | ---: |
| Private memory after restart | 353.4 MiB | 239.7 MiB |
| Private bytes per indexed entry after restart | 370.6 | 251.4 |
| Peak working set through scoped edits and restart | 729.6 MiB | 621.6 MiB |
| Path-query p95 | 29.36 ms | 25.20 ms |
| Common exact-count query p95 | 27.98 ms | 33.63 ms |
| Scoped create visibility p95 | 238.13 ms | 171.02 ms |
| Scoped rename visibility p95 | 262.61 ms | 212.03 ms |
| Scoped move visibility p95 | 244.12 ms | 195.05 ms |
| Scoped delete visibility p95 | 206.56 ms | 159.21 ms |

Each query metric used 100 samples. Each edit metric used 20. The post-edit folder manifest had zero missing, extra or duplicate entries in both builds. A separate correctness test moved a seven-level subtree and located the renamed file with a path term crossing the directory and filename boundary.

A profile of 88 tracked files in the real Velocity tree found 23 parents and paths up to five directories deep. Normalized full paths occupied 5,227 UTF-8 bytes. With shared parents, the parent strings account for 997 bytes and the already-stored name keys supply the suffixes. Name keys occupied 1,469 bytes. Interning the 80 distinct names could recover only 68 bytes of name payload before allocation and reference-count overhead. The synthetic corpus had 999,000 files in 1,000 parents. Its full file path keys accounted for 97.9 MB of payload, including 25.0 MB of already-stored name keys. The shared parent strings account for 73 KB and all file names were unique. These payload estimates exclude Rust container and allocator costs.

Keep parent sharing in the folder backend. Defer name interning. The exact-count scan regression on broad queries is visible in the provider benchmark. The desktop first page arrives while that scan completes.

## 5.4 Quicker warm launch

Folder restart took 1,474 ms on the unchanged corpus and 1,422 ms after an offline file edit, versus 1,851 ms and 2,155 ms on the Phase 4 build. Those are folder-provider initialization times.

The NTFS trial records snapshot decode, projection, scope validation and publication of the first searchable root separately. It can use the most recently recorded path in opt-in recents to prioritize validation of an already-configured whole-volume root. The first restored root becomes searchable after validation. A unit test passed for case-insensitive ordering, an out-of-scope recent path and a configured subfolder.

The elevated two-volume NTFS fixture passed snapshot persistence, offline rename, ACL revocation and independent recovery. The query for the revoked path returned no cached result while sampling searchable startup snapshots or after initialization. The replacement-volume check also passed.

| NTFS provider measurement | Configured order median | Recent root first median |
| --- | ---: | ---: |
| First searchable root | 14.39 ms | 10.75 ms |
| First open of the file on the second configured root | 14.81 ms | 10.95 ms |

The comparison used six alternating trials per mode on two disposable 128 MiB volumes. The result ranges overlapped. The offline rename took 6.76 ms from provider start to first open. The run after revoking access opened a readable file on the other root in 8.32 ms. These samples measure provider startup through opening a file handle.

A separate desktop runner sends Ctrl+Shift+F9 through Windows, types the fixture name, presses Enter, and verifies that Velocity opens the exact path. On the development host with the folder backend, it took 542 ms on the unchanged fixture and 678 ms after an offline rename. On the elevated host, the shortcut opened the exact file 353.5 ms after an offline rename and NTFS snapshot restore. That restore spent 103 µs decoding, 84 µs projecting, and 1,410 µs validating access. The first searchable root was published in 2,289 µs. The same desktop runner opened the seed file in 340.3 ms on the initial NTFS build.

The standalone build also passed an automatic sign-in run after reboot in the Windows 11 IoT Enterprise LTSC evaluation guest (build 26100.1742), using the standard account, the folder backend and software rendering. The shortcut-to-open time was 5,965.6 ms at sign-in and 5,495.3 ms on the subsequent offline-rename pass. The first searchable root appeared 66.1 ms and 57.9 ms after provider start, respectively. The sign-in task reached its first shortcut 260.8 seconds after Explorer started in the software-emulated guest. This records the fresh-sign-in flow with its automation and emulation delay. Stopwatch timing starts at shortcut injection, after that delay.

## 5.5 Stay responsive under churn

The folder-provider workload created 2,056 files in eight batches and moved a directory with 1,024 indexed files. Searches ran against a separate healthy root while mutations were in flight. The final manifest had zero missing, extra or duplicate paths. Eight normal-mode marker samples gave 90.6 ms event-to-visible p95. The directory move converged in 91.4 ms. Healthy-root query p95 was 1.18 ms. Idle process CPU was 15.6 ms across a 2.0 s window.

Multi-root merging took about 2–3 ms per measured publication. Swapping the snapshot under the write lock took about 20–35 µs. Leave the sorted merge unchanged for this workload. In a separate elevated SMB test, the healthy root kept updating while the share was disconnected, the share remained paused on reconnect, and resuming only that root found the offline rename with exact counts. The million-entry desktop run measured 102.3 ms first-paint p95 at idle and 130.2 ms during repeated live creates and deletes. Eight samples per mode produced zero stale frames. Snapshot reclamation in the live run took around 11 ms outside the publication lock.

## 5.6 Rare substring matches

The million-entry folder scan measured 28.27 ms p95 for a rare substring, 30.16 ms for a common query, and 26.11 ms for a miss over 100 samples per query. The manifest matched the disk throughout the comparison. The rare scan remained within the 30 ms provider budget used for this experiment. Defer a trigram index and its memory and update costs until a representative corpus exceeds that budget.

## 5.7 Low-impact indexing

Manage folders exposes **Low impact**. The preference persists with folder settings, and a starting default is available through `[indexing] low_impact = true`. When enabled, filesystem notifications coalesce for 500 ms. Windows reduces CPU, memory and I/O priority for background reconciliation. Search continues on the last snapshot and the status bar shows the delay. The per-folder **Reindex** action skips the background delay and runs at normal priority.

| Churn metric | Normal | Low impact |
| --- | ---: | ---: |
| Healthy-root query p95 | 1.18 ms | 1.17 ms |
| Event-to-visible p95 | 90.6 ms | 499.0 ms |
| Directory move to full manifest | 91.4 ms | 513.7 ms |
| Process CPU across the burst | 641 ms | 781 ms |
| Process write bytes across the burst | 18,046 | 81,021 |
| Idle CPU over two seconds | 15.6 ms | 15.6 ms |

CPU and logical I/O include the fixture writer, tracing and search polling. The longer low-impact run also polled more times. The test confirms the freshness trade-off and unchanged query responsiveness. Battery energy and physical disk traffic under external load remain unmeasured on this host.

## 5.8 Local speed test

`./tools/speed-test.ps1` launches two isolated desktop passes over a synthetic corpus, then exports JSON with first useful frame and exact-count frame samples, percentiles, state, renderer, tab count and preview mode. Every pass starts a fresh process and folder index. Each timed set follows warm-up, with the Windows file cache uncontrolled. Two ten-sample runs at 100,000 entries measured first-frame p95 of 56.8 and 56.9 ms and exact-count frame p95 of 62.6 and 56.9 ms.

## 5.9 Windows installer

The [Windows download page](../download.md) links from the README. The per-user Velopack test package uses an isolated app identifier and a pilot channel. The artifact verifier checks Windows x64 setup, package version, feed hashes and SHA-256 for the setup and portable files. The Windows CI job runs the unsigned build and checks without uploading assets. Signed builds require Authenticode verification against a supplied publisher subject. The unsigned x64 setup installed without elevation in a disposable standard-user Windows 11 guest. The software-emulated run took 46.4 seconds from launching Setup to opening the fixture from search. The portable ZIP also started search from a writable folder. Public discovery and download timing remain part of the signed release gate.

## 5.10 Velopack pilot

The application recognizes Velopack lifecycle hooks and stores installed settings outside the directory replaced during upgrades. The local pilot stages packages with checksum verification, deliberately invokes the updater, and tests configuration preservation and uninstall. The installed and portable applications leave automatic updates disabled. The Windows VM pilot rejected a deliberately truncated staging file, staged the complete package, installed 0.1.1 offline over 0.1.0, and started it with the original roots and shortcut. The explicit rollback to 0.1.0 and per-user uninstall passed. An earlier update hit a directory lock after a shell open. Installed builds now start in their persistent settings directory, which allowed the final pilot to replace the application directory with the editor still open. Production signing, a signed GitHub test feed, authenticated background downloads and first-launch failure recovery remain gated.

## Reproduce

Use new fixture paths for the churn comparison.

```powershell
cargo build --locked --release -p velocity-native --example index_churn
$env:RUST_LOG = 'velocity_native=debug,warn'
& target/release/examples/index_churn.exe target/churn-normal
& target/release/examples/index_churn.exe target/churn-low-impact --low-impact
./tools/speed-test.ps1
```


```powershell
cargo test --locked --workspace --all-features
cargo build --locked --release -p velocity-native --example search_bench
$corpus = Join-Path $PWD 'target/benchmark-typing-million'
# Prepare the corpus once if it does not already exist.
& target/release/examples/search_bench.exe $corpus 1000000 --prepare
& target/release/examples/search_bench.exe $corpus 1000000 --phase5
& target/release/examples/search_bench.exe $corpus 1000000 --folder
./tools/typing-during-rebuild.ps1 -Entries 1000000 -Trials 12 -ExistingRoot $corpus -CompareCount
# Run from an elevated Windows PowerShell session.
./tools/verify-ntfs-snapshot.ps1 -Persistence
cargo build --locked --release -p velocity-ui
./tools/verify-ntfs-snapshot.ps1 -WarmDesktopExecutable target/release/velocity-ui.exe
```

For a fresh-sign-in check, build the standalone executable with `cargo rustc --release --locked --no-default-features -p velocity-ui --bin velocity-ui -- -C target-feature=+crt-static`. Run `tools/verify-warm-launch.ps1` with `-Pass Seed` in a disposable guest using a writable fixture root and a private stage. Use `-Renderer winit-software` in a guest without GPU acceleration. Run it again with `-Pass Logon` from that account's sign-in task using the same executable, root, and stage. The receipt includes the time between Explorer startup and the shortcut. Use `-Pass Offline` for the rename and relaunch check.
