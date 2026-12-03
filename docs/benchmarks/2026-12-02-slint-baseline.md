# Slint release baseline · 2 December 2026

The current Slint release harness ran on Windows 11 Home Single Language 26H2 build `26300.10075`, a Core i7-13650HX with 20 logical processors, 16 GiB RAM and a WD PC SN560 NVMe SSD. The build used Rust 1.97.1 and `winit-femtovg`. Its source was the Slint working tree based on `155ab63ab9ea9043ab5e238b28e33dee15e25980`. The run directory contains the tracked patch and copies of the two untracked Slint sources used in the build. Desktop executable SHA-256 `301E0367A88DA28EECF3C03E1877B7B890FECF897BBD714B6664C12028065BBE`.

```powershell
pwsh -NoProfile -File tools/release-search-benchmark.ps1 -FolderOnly -DesktopTrials 20
```

The harness used the M11 generated corpora on the host drive, one root at a time, native name order and a 100-row limit. It timed the last edit to the first correct painted page on an already indexed root, with metadata deferred and the existing 150 ms debounce. Each desktop condition had 20 trials. The live workload repeatedly created and deleted a file. The provider benchmark separately sampled each query class 100 times after five warm-ups. Index startup used an empty Velocity index and a Windows filesystem cache that may have been warmed by corpus generation.

| Measurement | 100,000 entries | 1,000,000 entries |
| --- | ---: | ---: |
| Desktop first correct paint, idle p50 / p95 ms | 164.66 / 166.16 | 186.82 / 197.38 |
| Desktop first correct paint, live p50 / p95 ms | 164.36 / 166.62 | 186.94 / 194.05 |
| Native common query, p50 / p95 ms | 1.63 / 2.53 | 21.50 / 24.15 |
| Native rare query, p50 / p95 ms | 1.40 / 2.03 | 19.17 / 21.41 |
| Native path query, p50 / p95 ms | 2.23 / 3.19 | 26.49 / 30.37 |
| Initial folder index, ms | 173 | 2,796 |
| Warm restart, ms | 163 | 1,741 |

All 80 desktop trials yielded the expected first page, with zero stale frames. Both provider indexes matched the full expected paths and types with zero missing, extra or duplicate entries. Raw provider and desktop samples, build hashes and host metadata are in `target/m11-results-2026-12-02-202717`.

Everything 1.4.1.1032 x64 opened in an isolated desktop instance with the small fixture as its only configured root. Windows UI Automation observed `Receiving Floor Plan.png` in the expected `Acme\2026` directory and a one-object status. This confirms the desktop comparator is available for fixture trials. A timed head-to-head comparison still requires a shared measurement of first paint or correct open. [Everything command-line options](https://www.voidtools.com/support/everything/command_line_options/) · [Everything INI settings](https://www.voidtools.com/en-us/support/everything/ini/)

**Decision.** Keep this run as the current Slint control for the debounce experiment. At one million entries, the control exceeded the roadmap's 100 ms p95 target by 97.38 ms at idle and 94.05 ms under live updates. The experiment still needs paste and backspace, rapid Enter, blank time and CPU measurements. Discovery and onboarding require separate time-to-correct-open trials. See the [M12 release verification](../standalone-search-verification.md#clean-guest-results) for the packaged build's clean-VM sign-off.
