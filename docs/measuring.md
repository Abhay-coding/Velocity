# Build, test and measure Velocity

These steps give the same toolchain, test data and measurements for every version. Run them in PowerShell from the repository folder, without administrator rights.

## Toolchain

```powershell
. ./tools/build-env.ps1
```

This selects Rust 1.100.1 for `x86_64-pc-windows-gnullvm` and the llvm-mingw linker, for the current session only. It looks for llvm-mingw in `target/phase9-llvm` of any worktree, or in the folder named by `VELOCITY_LLVM_MINGW`. Add `-Release` for the flags of a published build.

`-Msvc` selects Microsoft C++ and stops when Visual Studio Build Tools or the Windows SDK are missing. Without them, Rust would start the first `link.exe` in PATH. With Git's Unix tools in PATH, that is a different program that fails with `link: extra operand`.

## Tests

Some tests start the app itself, so build it first:

```powershell
cargo build --locked -p velocity-ui --bin velocity-ui
```

```powershell
cargo test --workspace --locked --no-fail-fast
```

```powershell
cargo clippy --workspace --all-targets --locked
```

`tools/verify-desktop-controls.ps1` checks the real window. Tests and acceptance builds use a pretend Recycle Bin inside the temporary folder. `VELOCITY_REAL_WINDOWS` turns that off.

## Test data

```powershell
cargo run --locked -p velocity-ui --example fixture -- target/fixture 100000
```

This makes a folder with exactly that many entries: pictures, text, PDF, Office files, archives, nested folders, long paths, Unicode names, equal names in different folders and one large folder. The same count always gives the same names, sizes, contents and dates, and so the same digest. `--check target/fixture` prints the digest of an existing folder.

## Measurements

```powershell
. ./tools/build-env.ps1 -Release
```

```powershell
./tools/measure-baseline.ps1 -Build -Output target/measurements
```

| Part | What it measures |
| --- | --- |
| `app` | The plain release executable, from outside: size, start, index ready, index checked, idle use, memory, threads, handles and quitting |
| `engine` | Search without a window |
| `typing` | From an edit in the search field to the first painted rows and to the exact count |
| `desktop` | Opening folders, selecting everything, previews, copying, moving and the longest wait for the window |

`-Parts`, `-Entries` and `-Rounds` choose less or more. `-Executable` measures another build in the `app` part, such as a published one. `-OtherDrive` adds moves to a second drive. Close other programs first, stay on mains power, and compare only results from the same PC. Before each size, the script waits up to 10 minutes until other programs use less than 10% of the processor, and it records that load.

To repeat tab opening and closing, previews, split panes, and verified file transfers, use the desktop endurance run. Fifty rounds cover 100 tabs, 1,000 preview selections, and 100 transfers.

```powershell
./tools/measure-baseline.ps1 -Build -Parts desktop -Entries 1000 -Endurance -Rounds 50 -Output target/measurements/endurance
```

Use `-SoftwareRenderer` to measure through the executable's software rendering setting. Add `-PreviewStress` to a desktop run for rapid keyboard selection, repeated Quick Look navigation and resizing, and closing the preview while loading.

Use `-Responsiveness` with `-Parts desktop` to time selection callbacks in a 10,000-file folder and appearance changes. These times measure the callbacks themselves.

Two more benchmarks look at single parts. The first runs over 40 kinds of searches on a folder from **Test data**: exact, no match, typos, filters, every order, far pages and canceled ones. It also reads the folder by itself and stops if a filename or filter search gives a different count, order or page. Its `digest` lines show the rows of searches with typos. They must be the same for two versions.

```powershell
cargo run --release --locked --target x86_64-pc-windows-gnullvm -p velocity-native --example search_profile -- target/fixture 100
```

The second measures selecting and using 1 to 50,000 files in a folder and in the search results, next to the way it was done before v0.11.1.

```powershell
cargo test --release --locked --target x86_64-pc-windows-gnullvm -p velocity-ui --bin velocity-ui -- --ignored --nocapture --test-threads=1 selection_speed
```

To compare two versions, run them in turns: old, new, old, new. The same version can take twice as long while the processor is slowed down.

A start of a new copy reads Velocity from the drive, but Windows' own libraries are already in memory. It is not the same as the first start after Windows itself starts. The p99 is given only for 100 samples or more, and with fewer than 20 samples the p95 is the slowest one.
