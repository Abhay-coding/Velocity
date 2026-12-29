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

### Workspace release check

Run this on Windows with the supported LLVM MinGW toolchain, a normal desktop session and a drive that supports hard links.

```powershell
./tools/verify-workspace-release.ps1 -Offline
```

The command runs the core tests and the workspace and feature regression suites. Use `-FullUi` for all UI tests. Omit `-Offline` when Cargo still needs to fetch the locked dependencies. The JSON report and the two logs are written to `target/verification/` by default. The report records the commit, working-tree status, toolchain and each suite's outcome.

Before distributing a release, check the actual Windows installer with `tools/verify-installer-artifacts.ps1` and the portable archive with `tools/verify-standalone-package.ps1`. Record the signer, SHA-256 files and artifact version alongside the workspace report. Test the installer on a fresh Windows profile and check uninstall. Use a disposable fixture for Recycle Bin, Shelf, and cross-drive move scenarios, and capture the results at 100%, 150% and 200% scaling.

For a local pilot on the supported GNU LLVM toolchain, load `./tools/build-env.ps1 -Release` and build `velocity-ui` with `--release --locked --no-default-features --target x86_64-pc-windows-gnullvm`. Pass the resulting `velocity-ui.exe` to `tools/package-installer.ps1 -LocalTest -PilotExecutable`, along with the version and a fresh output directory. Run the installer verifier with `-LocalTest` and pass the same executable to the standalone verifier. The pilot channel uses a separate application ID. Stable packages use the normal MSVC signing workflow and require the trusted publisher and timestamp checks.

The `bookmarks::window_filters_and_edits_bookmarks_at_compact_and_wide_sizes` test renders fixtures at 100%, 150%, and 200%. Set `VELOCITY_WORKSPACE_SCREENSHOTS` to an existing output directory when running the test to save the PNGs. These are software-rendered window captures. Use the native desktop checks for live mixed-monitor DPI, assistive technology, and device behavior.

## Windows CI

The Windows quality workflow runs locked dependency resolution, native-only workspace compilation, all-feature Clippy, and the workspace test suite on Windows Server 2022. The generated `velocity-screens` crate has no independent runtime tests and is exercised through the app. The single-instance handoff test runs separately after building the executable. TAR.ZST compatibility also runs separately with a five-minute limit and logs each stage of archive creation and extraction. The portable job builds the MSVC release, checks ZIP contents and the Windows x64 GUI executable, and attaches the ZIP and its SHA-256 to the workflow run.

The formatting step records the workspace's existing rustfmt differences as a diagnostic. Clippy fails on errors and reports existing warnings. The two warnings in the vendored femtovg renderer are kept visible alongside the renderer's local changes. Windows dependency advisories are checked weekly and on manual runs. The installer verification has its own workflow.

For desktop controls, run these from an unlocked, non-elevated Windows session with the Rust MSVC toolchain and Windows SDK. An optional manual run on the default branch uses a dedicated interactive runner labeled `velocity-desktop` with GitHub Actions runner version 2.327.1 or newer.

```powershell
./tools/verify-desktop-controls.ps1 -WorkspaceViews
./tools/verify-desktop-controls.ps1 -Discovery
./tools/verify-desktop-controls.ps1 -Archives
./tools/verify-desktop-controls.ps1 -Integrations
./tools/verify-desktop-controls.ps1 -Integrations -Software
```

Tests marked ignored can be listed with `cargo test --workspace --locked --all-features -- --ignored --list`. Physical hotkeys, accessibility with desktop tools, phones, removable drives, live Recycle Bin operations, and tests requiring administrator rights or disposable NTFS volumes need the respective Windows setup. Hosted CI uses disposable fixtures and leaves Windows integration settings alone.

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

To compare two executables on one fixture, give both builds the same compiler, target and profile. The comparison runs baseline then candidate in the first round and switches the order in the next. It saves the raw sample values, peak memory, idle CPU time, executable hashes and supplied build profile in the report directory.

```powershell
./tools/compare-app.ps1 -Baseline target/old.exe -Candidate target/new.exe -Fixture target/fixture -BuildProfile 'release gnullvm' -Output target/measurements/comparison -Query 'Notes.txt'
```

The optional query measures the command-line round trip, including startup of the client process and communication with the warm app. Launch measurements share the Windows filesystem cache. The p99 appears when a run has at least 100 samples. With fewer than 20 samples, the p95 is the slowest measurement. Use the same machine, rendering mode and power settings for both builds.
