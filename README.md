# Velocity Search

Velocity is a keyboard-first Windows x64 app for finding files and folders by name. Choose a folder once, then use **Alt+Space** to search it from anywhere. Velocity indexes the locations you choose and updates the results as files change.

![Velocity Search in dark mode with matching files, a folder, and details for the selected file](docs/screenshots/search-results.png)

## Get started

1. Extract the standalone ZIP to a folder you can write to. To create the ZIP, follow [Build the portable ZIP](#build-the-portable-zip).
2. Run **velocity-ui.exe** under your regular Windows account.
3. Select **Choose folder** and pick a folder such as Documents, Downloads, or a project folder.
4. As soon as the folder is ready, type at least two characters and press **Enter** to open a result.

Velocity remembers your choice beside the app in `search-folder.toml`. Settings in `config.toml` are optional for first launch.

## Search and open files

| Shortcut | Action |
| --- | --- |
| Alt+Space | Show or hide Velocity |
| Up / Down | Move the selection one row |
| Page Up / Page Down | Move by a screenful. Page Down at the last loaded row loads the next page when available |
| Enter or double-click | Open the selected file or folder |
| Ctrl+Enter | Open the selected item's containing folder |
| Ctrl+L | Focus the selected item's full path in either layout |
| Escape or close window | Hide Velocity in the system tray |

Choose **Files** or **Folders** to filter the entire native search scope. Choose **All** to clear the type filter. If the query and a filter button conflict, clear the filter or edit the query.

The native backend loads 100 matches at a time by default. Use **Show next 100** to keep browsing. The footer shows your position in the full result set. If an index update reorders the results, Velocity keeps the selected path when it remains in the refreshed results. If it disappears, choose **Select first result** or select another row before opening anything.

When results share a filename, the location column shows the shortest parent paths that tell the displayed copies apart. Use **Full path** or **Ctrl+L** to focus the complete path, then **Ctrl+C** to copy it or **Escape** to return to search. The wide layout also shows item details and **Load metadata** for file size and modification time. You can switch between light and dark appearance from the window or the tray.

![Compact Velocity window in light mode with the Files filter selected](docs/screenshots/compact-layout.png)

### Search examples

| Query | Matches |
| --- | --- |
| `budget` | Names containing “budget”, regardless of case |
| `budget draft` | Names containing both terms in any order |
| `"budget draft"` | Names containing the whole phrase |
| `"C:\Work\Budget Draft"` | Full paths containing the quoted path |
| `ext:pdf;docx budget` | PDF or DOCX files with “budget” in the name |
| `file: budget` | Matching files |
| `folder: budget` | Matching folders |

Native search covers filenames and paths. For an Everything query such as `*budget*`, type `budget` in Velocity. Queries that depend on other wildcard, regex, or property operators require the [optional Everything backend](#optional-everything-backend).

## Manage your search scope

The status area shows the indexed count and which locations are ready, scanning, unavailable, or skipped. In a compact window, use **Index actions** to reveal the indexing controls.

- **Add or remove folders.** Open **Manage folders** to add another folder or remove one from the search scope. Velocity keeps your choices across restarts and preserves your hand-edited configuration. Files in ready locations remain searchable while new ones are scanned.
- **Configure paths or drives manually.** Copy [config.example.toml](config.example.toml) to `config.toml` beside the executable. Add absolute paths to `search.roots` or use `drives.drives` with drive letters such as `['D:']`. The folder controls save additions and removals separately. Quit from the tray and relaunch after editing the file.
- **Recover an unavailable location.** Check its path, connection, and your Windows permissions, then select **Retry**. Other readable roots stay searchable.
- **Pause, resume, or retry one folder.** Use the controls beside it in **Manage folders**. The row shows its last successful update. A paused folder keeps its last published search results while other locations continue updating.
- **Pause or rebuild the index.** **Pause** keeps the current results searchable. **Resume** and **Reindex** scan the configured locations again. Velocity uses the last published snapshot during a rebuild.

If you can't find an expected file, check the Files/Folders filter, the root status, and your exclusions. The native index skips junctions and supports exclusion globs such as `**/node_modules/**`.

The empty-results view shows the active type filter and the status of each folder in scope. It offers a task-specific action such as **Clear type filter**, **Retry unavailable folder**, or **Manage folders**.

If `config.toml` has an error, Velocity opens a recovery window with the file path and diagnostic. Choose **Edit config**, save your correction, then select **Retry**. Choose **Search a folder for now** to use a temporary session while keeping the original file intact.

## Optional settings

These settings belong in `config.toml`.

| Setting | What it controls |
| --- | --- |
| `hotkey.key` | Initial global shortcut. The default is `Alt+Space`, and a shortcut saved in the app takes precedence |
| `ui.theme` | Appearance at startup. Use `"light"` or `"dark"` to choose explicitly. Changes in the app apply to the current session |
| `ui.max_results` | Number of results per page |
| `ui.placement` | Set `"active_monitor"` to open Velocity on the monitor of the active window when the shortcut is pressed. The default `"last_position"` keeps its last position |
| `excludes.patterns` | Exclusion globs when `excludes.enabled` is true |
| `search.ntfs_snapshots` | Whether to use NTFS snapshots when searching a whole local drive |

Use **Shortcut** in the window or **Change shortcut** from the tray. Enter a combination such as `Ctrl+Shift+F9` and select **Save shortcut**. Velocity asks Windows to register it before saving it. Use **Show search** in the tray if the shortcut is unavailable. **Quit Velocity Search** closes the app and stops indexing.

Velocity follows Windows contrast themes, animation preferences, and text size. Windows accessibility tools can read the query, folder scope, result count, and current selection. **Ctrl+L** brings the selected item's full path into a read-only field.

### NTFS snapshots

The default folder index scans your chosen locations at startup. On a whole local NTFS drive such as `D:\`, `search.ntfs_snapshots = true` lets Velocity reuse a saved index and apply changes from the drive's journal. Snapshots live in `%LOCALAPPDATA%\Velocity\index`. Velocity checks current directory access before serving restored results. If it cannot read the volume or its journal, the status shows **Folder fallback** and Velocity uses folder indexing.

### Optional Everything backend

To compare against Everything, build with `cargo build --release --locked -p velocity-ui --features everything` and set `search.backend = 'everything'` in `config.toml`. Start Everything and put a compatible `es.exe` next to Velocity or on `PATH`. You can also set `VELOCITY_ES_PATH` to its full path. The standard portable build uses the native backend.

The status shows the exact ES executable. An unsupported command points to an incompatible ES client. An unavailable IPC connection points to the Everything desktop process or its connection. **Result count unavailable** means the search succeeded and the returned rows are usable.

## Build the portable ZIP

From a clean checkout on Windows x64, install the Rust MSVC toolchain, Visual Studio C++ Build Tools, and PowerShell 7. Run this command from the repository root.

```powershell
pwsh -NoProfile -File tools/package-standalone.ps1
```

The script creates `target/velocity-standalone-windows-x64-<revision>.zip` and prints its SHA-256 hash.

## Development

```powershell
cargo run --locked -p velocity-ui
cargo test --locked --workspace --all-features
cargo clippy --locked -p velocity-everything --all-targets -- -D warnings
pwsh -NoProfile -File tools/verify-desktop-controls.ps1
pwsh -NoProfile -File tools/verify-desktop-controls.ps1 -Accessibility
```

| Crate | Role |
| --- | --- |
| [velocity-ui](velocity-ui) | Slint desktop interface, folder picker, global shortcut, tray, and Windows Shell actions |
| [velocity-native](velocity-native) | Filename search, folder indexing, Windows change monitoring, and NTFS snapshots |
| [velocity-core](velocity-core) | Provider interfaces, search data types, and configuration |
| [velocity-everything](velocity-everything) | Optional adapter for Everything's CLI |
| [velocity-mft](velocity-mft) | Experimental NTFS record parser |

See the [Windows release checks](docs/standalone-search-verification.md), [portable baseline](docs/benchmarks/2026-12-03-portable-baseline.md), [typing timing report](docs/benchmarks/2026-12-03-typing-debounce.md), and [Windows setup checks](docs/benchmarks/2026-12-04-phase-3-setup.md) for test procedures and results.
The [desktop verification report](docs/benchmarks/2026-12-04-phase-3-desktop.md) covers empty results, Everything diagnostics, monitor placement, and accessibility.
