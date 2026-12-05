<h1 align="center">Velocity Search</h1>

<p align="center"><strong>Keyboard-first file search for Windows</strong></p>

<p align="center">
  Press <kbd>Alt</kbd> + <kbd>Space</kbd>, type a name, and press <kbd>Enter</kbd> to open it.
  Velocity indexes the folders you choose and updates the results as files change.
</p>

<p align="center">
  Windows x64 · Portable ZIP · Built with Rust and Slint
</p>

<p align="center">
  <a href="#get-started"><strong>Get started</strong></a> ·
  <a href="#search-examples">Search examples</a> ·
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="#development">Development</a>
</p>

![Velocity Search in dark mode showing matching files and folders, with details for the selected result](docs/screenshots/search-results.png)

## What you can do

| | |
| --- | --- |
| **Find files and folders from any app** | Use the global shortcut to search by filename or path, then open the result or reveal it in File Explorer. |
| **Search only the locations you choose** | Start with Documents, Downloads, or a project folder. Add more folders from the app and keep searching ready locations while new ones are indexed. |
| **Narrow results as you type** | Filter by file type, match an exact phrase, or search for several words in any order. Distinguish duplicate filenames by their parent paths. |
| **Use the native search engine offline** | The standard Windows build indexes locally and runs under a regular Windows account. Everything integration is available as an optional build feature. |

## Get started

Build from source on **Windows x64**. You’ll need the Rust MSVC toolchain, Visual Studio C++ Build Tools, and PowerShell 7.

```powershell
git clone https://github.com/Abhay-coding/Velocity.git
cd Velocity
cargo run --release --locked -p velocity-ui
```

1. Select **Choose folder** and pick a location to index.
2. Once it’s ready, type at least two characters. Use <kbd>↑</kbd> and <kbd>↓</kbd> to select a result, then press <kbd>Enter</kbd>.
3. Press <kbd>Esc</kbd> to hide Velocity in the tray. Press <kbd>Alt</kbd> + <kbd>Space</kbd> to show it again.

The app remembers your folder choices. When you run the portable build, extract it to a writable directory so Velocity can save `search-folder.toml` beside the executable.

### Build the portable ZIP

Run this from a clean checkout with the Windows x64 MSVC toolchain.

```powershell
pwsh -NoProfile -File tools/package-standalone.ps1
```

The script writes `target/velocity-standalone-windows-x64-<revision>.zip` and prints its SHA-256 hash. Extract the ZIP and run **velocity-ui.exe**.

## Search examples

| Type this | To find |
| --- | --- |
| `budget` | Names containing “budget”, regardless of case |
| `budget draft` | Names containing both words in any order |
| `"budget draft"` | Names containing the exact phrase |
| `"C:\Work\Budget Draft"` | Full paths containing the quoted path |
| `ext:pdf;docx budget` | PDF or DOCX files whose names contain “budget” |
| `file: budget` | Matching files only |
| `folder: budget` | Matching folders only |

The native engine searches filenames and paths. For substring matching, type `budget`. For advanced Everything operators such as regex, use the [optional Everything backend](#optional-everything-backend).

<details>
<summary><strong>Keyboard shortcuts and result controls</strong></summary>

| Shortcut | Action |
| --- | --- |
| <kbd>Alt</kbd> + <kbd>Space</kbd> | Show or hide Velocity |
| <kbd>↑</kbd> / <kbd>↓</kbd> | Move between results |
| <kbd>Page Up</kbd> / <kbd>Page Down</kbd> | Move by one screen. Page Down at the last loaded row fetches more matches when available |
| <kbd>Enter</kbd> or double-click | Open the selected result |
| <kbd>Ctrl</kbd> + <kbd>Enter</kbd> | Open its containing folder |
| <kbd>Ctrl</kbd> + <kbd>L</kbd> | Focus its full path. Use <kbd>Ctrl</kbd> + <kbd>C</kbd> to copy it |
| <kbd>Esc</kbd> | Return from the path field or hide the window in the tray |

**Files** and **Folders** apply to the entire native search scope. Select **All** to clear the filter. The native backend loads 100 matches at a time by default. Use **Show next 100** to continue browsing. If an index refresh removes the selected item, select a new result before opening it.

The wide layout shows item details and loads size and modification time on request. Switch between light and dark appearance in the window or tray. Velocity follows Windows contrast themes, animation preferences, and text size.

<img src="docs/screenshots/compact-layout.png" width="620" alt="Compact Velocity window in light mode with the Files filter selected">

</details>

## Indexing and settings

Open **Manage folders** to add, remove, pause, resume, or retry a location. In the compact layout, open **Index actions** first. A paused folder keeps its last published results. Other ready locations stay searchable during scans or when a location becomes unavailable. **Reindex** rebuilds the configured scope while keeping the last published index available.

<details>
<summary><strong>Configuration, NTFS snapshots, and recovery</strong></summary>

Copy [config.example.toml](config.example.toml) to `config.toml` beside the executable to configure absolute folder paths with `search.roots` or whole drives with `drives.drives`. Quit from the tray and relaunch after editing the file. Additions and removals made in the folder controls are stored separately.

| Setting | What it controls |
| --- | --- |
| `hotkey.key` | Initial global shortcut. A shortcut saved through the app takes precedence |
| `ui.theme` | Startup appearance, using `"light"` or `"dark"` |
| `ui.max_results` | Number of results per page |
| `ui.placement` | Use `"active_monitor"` to open on the active window’s monitor, or `"last_position"` to remember the window location |
| `excludes.patterns` | Exclusion globs such as `**/node_modules/**` when `excludes.enabled` is true |
| `search.ntfs_snapshots` | Reuse an index snapshot and replay journal changes for a whole local NTFS drive |

Use **Shortcut** in the window or **Change shortcut** from the tray to register a new global hotkey. If a shortcut is unavailable, open Velocity with **Show search** in the tray.

The default folder index scans your chosen locations at startup and skips junctions. For whole NTFS volumes, snapshots live in `%LOCALAPPDATA%\Velocity\index`. Velocity checks current directory access before serving restored results and falls back to folder indexing when it cannot read the volume or its journal.

If a folder goes offline, check its path, connection, and permissions, then select **Retry**. If `config.toml` is invalid, choose **Edit config** and then **Retry**, or use **Search a folder for now** for a temporary session.

</details>

### Optional Everything backend

Build with `cargo build --release --locked -p velocity-ui --features everything` and set `search.backend = 'everything'` in `config.toml`. Start Everything and put a compatible `es.exe` beside Velocity or on `PATH`. You can also point `VELOCITY_ES_PATH` to the executable. The status area shows the executable in use and reports CLI or IPC failures.

## Benchmarks

In the documented typing experiment, the first correct results on a warm index of **one million entries** appeared in **76 ms median** and **80 ms p95** across 20 typing trials. The timing runs from the final edit to the first correct paint on the Windows test host.

[Typing benchmark and reproduction steps](docs/benchmarks/2026-12-03-typing-debounce.md) · [Side-by-side recording](docs/benchmarks/typing-before-after.gif) · [Portable ZIP verification](docs/standalone-search-verification.md)

## Development

| Crate | Role |
| --- | --- |
| [velocity-ui](velocity-ui) | Slint desktop UI, global shortcut, tray, and Windows Shell actions |
| [velocity-native](velocity-native) | Filename and path matching, folder indexing, change monitoring, and NTFS snapshots |
| [velocity-core](velocity-core) | Search provider interfaces, shared types, and configuration |
| [velocity-everything](velocity-everything) | Optional adapter for Everything’s CLI |
| [velocity-mft](velocity-mft) | Experimental NTFS record parser |

```powershell
cargo test --locked --workspace --all-features
cargo clippy --locked -p velocity-everything --all-targets -- -D warnings
pwsh -NoProfile -File tools/verify-desktop-controls.ps1
pwsh -NoProfile -File tools/verify-desktop-controls.ps1 -Accessibility
```

[Portable build baseline](docs/benchmarks/2026-12-03-portable-baseline.md) · [Windows setup checks](docs/benchmarks/2026-12-04-phase-3-setup.md) · [Desktop and accessibility checks](docs/benchmarks/2026-12-04-phase-3-desktop.md)

If Velocity helps you find your files, you can star it on GitHub. To report a problem or request a feature, [open an issue](https://github.com/Abhay-coding/Velocity/issues).
