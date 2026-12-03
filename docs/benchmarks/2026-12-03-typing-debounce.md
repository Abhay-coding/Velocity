# Slint typing debounce experiment · 3 December 2026

**Decision.** Use a 30 ms cancellable delay. It met the 100 ms p95 target for all three edits. Immediate search painted sooner, but sustained typing averaged 441 ms of process CPU time per sequence compared with 129 ms at 30 ms and 105 ms at 150 ms. The matcher, order, 100-row page limit and deferred metadata stayed the same.

| Edit | Delay | First correct paint p50 / p95 | Blank p95 | Mean process CPU per sequence |
| --- | ---: | ---: | ---: | ---: |
| Typing | 150 ms | 185.56 / 188.54 ms | 188.54 ms | 104.69 ms |
| Typing | 30 ms | 75.81 / 80.30 ms | 80.30 ms | 128.91 ms |
| Typing | Immediate | 34.04 / 38.82 ms | 38.82 ms | 441.41 ms |
| Paste-style insertion | 150 ms | 185.73 / 188.79 ms | 188.79 ms | 78.91 ms |
| Paste-style insertion | 30 ms | 73.80 / 83.11 ms | 83.11 ms | 52.34 ms |
| Paste-style insertion | Immediate | 30.26 / 35.80 ms | 35.80 ms | 46.09 ms |
| Backspace | 150 ms | 188.89 / 196.36 ms | 196.36 ms | 79.69 ms |
| Backspace | 30 ms | 73.38 / 80.65 ms | 80.65 ms | 61.72 ms |
| Backspace | Immediate | 31.58 / 37.05 ms | 37.05 ms | 76.56 ms |

The Windows development host ran the current Slint build with `winit-femtovg` and a warm, idle folder index. The M11 generator created exactly one million entries. The harness rotated delay order and discarded one warm-up per edit and delay. Each cell has 20 samples. Paint latency starts at the final edit. Blank time counts the interval with no visible rows between that edit and the correct page. CPU is total user and kernel process time from the first edit to observation of the correct paint. Paste-style insertion sends the query to the Slint text field as one edit. It leaves the system clipboard untouched.

All 180 trials displayed the expected file with metadata deferred. For each delay, pressing Enter before results arrived opened only the new query’s file. Editing again before completion canceled the queued open.

After setting 30 ms as the default, the existing desktop harness confirmed 79.06 / 92.71 ms p50 / p95 at idle and 79.04 / 88.74 ms during repeated file creation and deletion. Each condition ran ten trials with zero stale frames. The live log is `target/roadmap-typing-live.log`.

Run from the repository root with a prepared M11 corpus. The first command uses the existing generator’s release example executable and a fresh directory. The second command builds and runs the desktop comparison.

```powershell
New-Item -ItemType Directory target/roadmap-typing-million
target/release/examples/search_bench.exe target/roadmap-typing-million 1000000 --prepare
./tools/typing-during-rebuild.ps1 -CompareDebounce -Entries 1000000 -Trials 20 -ExistingRoot (Resolve-Path target/roadmap-typing-million)
```

Raw samples are in `target/roadmap-typing-million.log`. Measured executable SHA-256 `06F7526F7BEC1BD8D04A26E709043432E2BDDA5B734C18FE74D5C9EAA51AA255` from the working tree based on `82387e7aaa926a9aabc7304983ae7464c21f27c1`.

The side-by-side recording in `target/roadmap-typing-before-after.gif` uses Slint snapshots from a separate run. At 125 ms in the recording, the 30 ms view already shows the correct row and the control is still searching. Set `VELOCITY_TYPING_RECORD_DIR` to a directory before running the comparison command to capture timestamped RGBA frames instead of timing samples.
