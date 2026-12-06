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

The disposable two-volume acceptance fixture includes an alternating warm-open comparison, an offline rename and a query for a path whose directory access was revoked while closed. The Windows session lacked an administrator token and the elevation request was canceled, so NTFS timing and the revoked-directory check remain pending. The immediately-after-login and post-edit physical hotkey-to-open checks also remain pending. The fixture measures provider startup through opening a file handle.

## Reproduce

```powershell
cargo test --locked --workspace --all-features
cargo build --locked --release -p velocity-native --example search_bench
$corpus = Join-Path $PWD 'target/roadmap-typing-million'
# Prepare the corpus once if it does not already exist.
& target/release/examples/search_bench.exe $corpus 1000000 --prepare
& target/release/examples/search_bench.exe $corpus 1000000 --phase5
& target/release/examples/search_bench.exe $corpus 1000000 --folder
./tools/typing-during-rebuild.ps1 -Entries 1000000 -Trials 12 -ExistingRoot $corpus -CompareCount
# Run from an elevated Windows PowerShell session.
./tools/verify-ntfs-snapshot.ps1 -Persistence
```
