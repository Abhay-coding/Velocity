# Velocity Search

A keyboard-first Windows desktop app for finding files and folders. Velocity builds an in-memory filename index for the folders you choose and searches it from a resizable Slint interface built with Rust.

![Velocity Search in dark mode with matching files, a folder, and details for the selected file](docs/screenshots/search-results.png)

*Desktop screenshot with synthetic project files.*

## What you can do

- Search by filename with case-insensitive substrings, AND terms, quoted phrases, paths, or extension lists such as `ext:pdf;docx budget`.
- Use **Files** or **Folders** to narrow matches across the full native index. Choose **All** to clear the filter.
- Browse beyond the first 100 native results with **Show next 100**. The footer shows the selected result’s position in the full match list.
- Inspect a selection’s path and use **Load metadata** to retrieve its size and modification time. Compact windows give the full width to the results list.
- Open a result or its containing folder from the keyboard or the action buttons.
- Keep the selected path as live updates reorder the results. If the selection disappears, choose **Select first result** to resume browsing.
- Switch between light and dark appearance from the window or the system tray.

![Compact light-mode window with the Files filter selected](docs/screenshots/compact-layout.png)

## Get started

Extract the standalone Windows x64 ZIP into a folder you can write to. Copy `config.example.toml` to `config.toml` beside `velocity-ui.exe`, then edit `search.roots` to list the absolute paths you want to search. Launch `velocity-ui.exe` under your regular Windows account. The ZIP uses Velocity’s native folder index and requires only Windows.

To build the ZIP from a clean checkout, use the x64 Windows Rust MSVC toolchain and Visual Studio C++ Build Tools.

```powershell
pwsh -NoProfile -File tools/package-standalone.ps1
```

The app scans readable folders on startup. The bottom of the window reports the indexed count, each root's active backend, and which locations are scanning, ready, unavailable, or skipped. Once a folder is ready, type at least two characters to search it.

| Input | Action |
| --- | --- |
| Alt+Space | Show the search window |
| ↑ / ↓, Page Up / Page Down | Move through results. Press Page Down on the last loaded row to load more native results |
| Enter or double-click | Open the selected result |
| Ctrl+Enter | Open its containing folder |
| Escape or close window | Hide the window |

Use **Show search** in the system tray to bring the window back, or **Quit Velocity Search** to exit. If a configured root is unavailable, check its path, connection and permissions, then select **Retry** to recheck the affected scope. Other readable roots stay searchable.

### Native search syntax

| Query | Matches |
| --- | --- |
| `budget draft` | Names containing both terms in any order |
| `"budget draft"` | Names containing the full phrase |
| `"C:\Work\Budget Draft"` | Full paths containing that phrase |
| `ext:pdf;docx budget` | PDF or DOCX files with `budget` in the name |
| `file: budget` or `folder: budget` | Only files or only folders across the full index |

For saved Everything searches, use a plain substring in place of a simple wildcard such as `*budget*`. Use the table to rewrite extension alternatives and type filters. Queries using `|`, `!`, `< >`, other wildcards, case or regex modifiers, macros, or content and property predicates display an unsupported expression message. Use the comparison build for searches that depend on those features. [Everything search syntax](https://www.voidtools.com/support/everything/search_syntax/)

## Configuration

Put `config.toml` beside `velocity-ui.exe`. Add absolute folders under `search.roots`. You can also set `drives.drives` to a list of drive letters such as `['D:']`. Native indexing skips junctions and applies the globs in `excludes.patterns` when `excludes.enabled` is true. A glob such as `**/node_modules/**` excludes the matching subtree. `ui.max_results` controls the displayed page size and `ui.theme` controls the startup appearance. Theme changes made in the window apply to the current session.

**Pause** keeps the previous snapshot searchable. **Resume** and **Reindex** scan the configured roots again. Searches use the last published snapshot during a rebuild. The current folder index rebuilds from disk at launch.

Set `hotkey.key` to change the global shortcut from `Alt+Space`. Windows supports combinations such as `Ctrl+Shift+F9`. The tray can reopen search when a shortcut is unavailable.

Set `search.ntfs_snapshots = true` to use NTFS snapshots for whole local drives such as `D:\`. Velocity checks directory access under the running account before adding names to search, including additional hard-link names. It reads the volume's change journal to update results as files and folders change. After a restart, it validates the saved snapshot in `%LOCALAPPDATA%\Velocity\index`, checks current directory access, and catches up from the saved journal position. A missing, damaged, or outdated snapshot triggers a rebuild. When the account cannot read the volume or its journal, Velocity uses folder indexing automatically. Folder indexing remains the default.

If the status says **Set search.roots in config.toml**, check that the filename and location match the executable and that the list contains absolute paths. After editing the configuration, quit from the tray and relaunch. If a search result is missing, check the selected type filter, the root status, and any exclusions that apply to the path. **Folder fallback** means the optional reader could not use the volume or its journal and the folder index is active.

### Everything comparison

For a comparison build, run `cargo build --release --locked -p velocity-ui --features everything` and set `search.backend = 'everything'` in `config.toml`. Start Everything and put `es.exe` beside the executable or on `PATH`, or set `VELOCITY_ES_PATH` to its full path.

## Development

```powershell
cargo build --locked --workspace
cargo test --locked --workspace
cargo run --locked -p velocity-ui
```

| Crate | Role |
| --- | --- |
| [velocity-ui](velocity-ui) | Slint interface, keyboard navigation, tray, and Windows file opening |
| [velocity-everything](velocity-everything) | Process adapter for the Everything CLI |
| [velocity-core](velocity-core) | Provider interface, data types, and configuration |
| [velocity-native](velocity-native) | Native folder index, scoped NTFS snapshots and journal replay, query engine, and Windows change notifications |
| [velocity-mft](velocity-mft) | Experimental NTFS parser and synthetic record tests |

See [standalone search verification](docs/standalone-search-verification.md) for the fixture, tested behavior and release gates.
See the [typing benchmark](docs/benchmarks/2026-12-03-typing-debounce.md) for first-paint and CPU measurements.
