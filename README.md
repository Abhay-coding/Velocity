<h1 align="center">
  <img src="docs/screenshots/readme-hero.webp" alt="Velocity Search" width="1200">
</h1>

<p align="center">
  <strong>Keyboard-first file search for Windows</strong><br>
  Open the search window from any app with <kbd>Alt</kbd> + <kbd>Space</kbd>.
</p>

<p align="center">
  <a href="docs/download.md"><strong>Windows downloads</strong></a> ·
  <a href="#get-started">Build from source</a> ·
  <a href="#search-examples">Try a search</a> ·
  <a href="#benchmarks">See the benchmarks</a> ·
  <a href="#development">Explore the Rust workspace</a>
</p>

<p align="center">
  <a href="docs/screenshots/search-results.png"><img src="docs/screenshots/readme-preview.webp" alt="Velocity’s dark search window showing results for brief and details for the selected file" width="820"></a>
</p>

**Find the right file without leaving the keyboard.** Velocity searches filenames and paths in the folders you choose and updates its local index as files change. Press <kbd>Enter</kbd> to open a match or <kbd>Ctrl</kbd> + <kbd>Enter</kbd> to reveal it in File Explorer.

## Get started

You’ll need **Windows x64**, the **Rust MSVC toolchain**, and **Visual Studio C++ Build Tools**. The default build uses Velocity’s native index and runs under a regular Windows account.

```powershell
git clone https://github.com/Abhay-coding/Velocity.git
cd Velocity
cargo run --release --locked -p velocity-ui
```

1. Select **Choose folder** and pick a location to index.
2. Once it’s ready, type at least two characters. Use <kbd>↑</kbd> and <kbd>↓</kbd> to select a result, then press <kbd>Enter</kbd>.
3. Press <kbd>Esc</kbd> to hide Velocity in the tray. Press <kbd>Alt</kbd> + <kbd>Space</kbd> to bring it back.

<details>
<summary><strong>Build the portable ZIP</strong></summary>

Run this from a clean checkout with PowerShell 7 and the Windows x64 MSVC toolchain.

```powershell
pwsh -NoProfile -File tools/package-standalone.ps1
```

The script writes `target/velocity-standalone-windows-x64-<revision>.zip` and prints its SHA-256 hash. Extract it to a writable directory and launch **velocity-ui.exe**. Velocity saves your folder choices in `search-folder.toml` beside the executable.

</details>

## Search examples

Start with part of a name, then narrow the result set with phrases, extensions, paths, or the **Files** and **Folders** buttons.

| Try typing | Matches |
| :--- | :--- |
| `budget` | Names containing “budget”, regardless of case |
| `budget draft` | Names containing both words in any order |
| `"budget draft"` | Names containing the exact phrase |
| `"C:\Work\Budget Draft"` | Full paths containing the quoted path |
| `ext:pdf;docx budget` | PDF or DOCX files whose names contain “budget” |
| `file: budget` | Matching files only |
| `folder: budget` | Matching folders only |
| `ext:pdf in:"Client Work" exclude:draft` | PDFs in folders named **Client Work**, with draft names excluded |

If native search finds no exact match, a query such as `quaterly budg ext:pdf` can show up to five suggestions with matching letters highlighted. Path, file type, and extension filters still apply. Use the arrow keys to select a suggestion before pressing Enter.

Choose **Search here** on a result to limit the current search to that folder. Press **Ctrl+Shift+L** to widen the search again. Toggle **Saved searches** to open or close the sidebar. In a wide window, drag its left edge to resize it. Choose **Save search** to keep the current search text, filters, and folder, or click a saved name to run it. Velocity keeps up to 20 searches in `saved-searches.toml` beside the executable.

Open **Filters** to narrow results by file format, folder, excluded filename text, or modification date. Under **Modified**, choose **Calendar**, select one day or two dates for a range, and apply the selection. The search box keeps your search text, and **Filters** shows how many filters are active. Open it again to remove a filter. You can also type operators directly and use the suggested corrections.

Try `PDFs in Downloads modified last week`. Velocity previews the filters and their local dates. Press **Enter** or choose **Apply filters** to run and edit the resulting query. You can also enter `modified:2026-12-01..2026-12-05` directly. The dates are inclusive and use the file's actual last modification time.

Choose **Pin folder** from a result to add its folder to the blank search screen. **Enable recents** adds files opened from Velocity. Turn recents off or clear them at any time. Pins and recent files are stored locally in `history.toml` beside the executable, and unavailable paths are hidden.

Choose **Enable launcher** on the blank search screen, then use `>` before an app, Windows Settings page, or bookmark name. The launcher reads Start menu shortcuts and local Edge and Chrome bookmarks. With recents enabled, it learns from the items you open and the searches that led to them. **Reset ranking** clears those preferences.

> [!TIP]
> When several files share a name, the location column shows the shortest paths that distinguish the visible results. Press <kbd>Ctrl</kbd> + <kbd>L</kbd>, then <kbd>Ctrl</kbd> + <kbd>C</kbd>, to copy the selected item’s full path.

Press ↑ or ↓ from the search box to focus the results, then press <kbd>Space</kbd> to preview the selected item. Use ↑ and ↓ in the preview to compare results, <kbd>Enter</kbd> to open the current item, or <kbd>Esc</kbd> to return to the selected row. Velocity previews local text, PNG, JPEG, BMP, and WebP files, lists the first 32 entries in ZIP archives up to 8 MiB, and shows the first frame of Motion JPEG AVI videos up to 24 MiB. Other items show available details. In the wide layout, choose **Show preview here** to preview beside the results.

<details>
<summary><strong>More shortcuts and the compact layout</strong></summary>

- <kbd>Page Up</kbd> and <kbd>Page Down</kbd> move a screen at a time. At the last loaded row, <kbd>Page Down</kbd> fetches more results if available. The default page size is 100.
- <kbd>Esc</kbd> returns from the full-path field to search or hides the window in the tray.
- **All** clears the file or folder filter. If a refresh removes the selected result, select a new one before opening it.
- The wide layout shows item details. Choose **Load metadata** for size and modification time. Switch between light and dark appearance in the app or tray. Velocity follows Windows contrast themes, animation preferences, and text size.

<p align="center">
  <img src="docs/screenshots/compact-layout.png" alt="Compact Velocity window in light mode with the Files filter selected" width="395">
</p>

</details>

## Browse archives and search their members

Open an archive from Search or the workspace to browse its folder tree. Use the breadcrumbs to go back, type to filter the current folder, and press <kbd>Space</kbd> to preview a selected text file or image. **Extract file** copies the selected member to a folder you choose, using its filename. Velocity leaves existing files and the source archive in place.

Choose **Archives → Add project folder** to opt a folder into ZIP member search. Results show the archive and member together, such as `release.zip › docs/setup.md`. Open a result to select that member in its archive. Searches and **Refresh** check for added, changed, or deleted ZIPs. Velocity saves the project opt-in locally and keeps member names in memory for the session. **Remove project** turns the search off for that folder.

[Archive format capabilities and limits](docs/archive-capabilities.md)

Use **File operations** in Workspace to transfer files, review a batch rename, create archives, or inspect disk usage. Use **Add to Shelf** in the command palette to keep a reference to selected files. **Downloads reminders** is available from the command palette and the Windows tray menu.

[Phase 8 file tools and validation](docs/phase-8-file-tools.md)

## Find text, screenshots, and copies

Open **Find in files** from Search or from the command palette in Search or Workspace. Choose **Add folder** and select a folder to search. **Content** finds phrases in text and Markdown, shows the matching line, and opens the file with <kbd>Enter</kbd>. **Screenshots** searches text recognized by Windows OCR and shows the source image. **Related** is a local search pilot for paraphrased queries.

Use **Duplicates → Verify duplicates** for a read-only check of matching copies and hard links. Use **Drive catalog → Catalog folder** to keep a list of filenames from a drive you choose. Offline matches are available in **Drive catalog** and open when the same volume and file are available.

[Phase 9 content discovery and validation](docs/phase-9-content-discovery.md)

## Browse folders in the workspace

Select a folder result and choose **Open in tab**, or move keyboard focus to the result and press <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>Enter</kbd>. Velocity switches from compact search to the workspace and returns to search when you close it. Double-click a folder to enter it, or use the address field to open any readable folder by its absolute path. Browsing a folder outside your search roots leaves the index unchanged. Folders with more than 10,000 listed items show a partial-listing status.

Use the breadcrumbs or Back, Forward, and Up to navigate. <kbd>Ctrl</kbd> + <kbd>L</kbd> edits the address, <kbd>Ctrl</kbd> + <kbd>T</kbd> opens the current location in a new tab, <kbd>Ctrl</kbd> + <kbd>Tab</kbd> switches tabs, and <kbd>Ctrl</kbd> + <kbd>W</kbd> closes the current tab. <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>T</kbd> reopens a closed tab. From **Tabs**, you can reorder, duplicate, detach, or open an indexed search tab.

Enter a filename filter in the current folder, or select **Subfolders** to look in its descendants. Press <kbd>Esc</kbd> to return to the previous folder selection. A subfolder search scans up to 100,000 entries, and an indexed search tab shows up to 1,000 results. Velocity marks incomplete listings in the pane footer.

Choose **Split** for two independent locations and <kbd>F6</kbd> to switch between them. **Show in other pane** selects the current result in its containing folder while keeping the search or folder view you started from.

Under **Workspaces**, enter a name and choose **Save** to keep your tabs, active pane, queries, selections, and scroll positions. Open **Workspace** from compact search after restarting Velocity and select the saved name. If a folder is unavailable, its pane keeps the address so you can refresh it when it comes back.

### Commands and file selection

Press <kbd>Ctrl</kbd> + <kbd>K</kbd> to search commands. In the workspace, <kbd>Ctrl</kbd> + <kbd>P</kbd> finds a tab, <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>P</kbd> lists folders visited in this session, and <kbd>Alt</kbd> + <kbd>P</kbd> toggles the preview. Choose **Keyboard shortcuts** in the command palette to change an action’s binding. Velocity rejects chords already in use or reserved for navigation.

Focus a result and press <kbd>Ctrl</kbd> + <kbd>Space</kbd> to mark it, or use Ctrl+click. Then press <kbd>Shift</kbd> + <kbd>F10</kbd> or right-click to open **File actions**. **Copy path** and **Copy filename** put marked items on separate lines in the order you marked them. **Open containing folder** uses the focused result. With no marks, the copy actions use the focused result too.

### Folder views and places

Use **View** to switch between Details, Grid, Compact, and Columns. Details supports optional Date, Type, and Size columns. Use the same menu to sort by name, modification date, size, or type, and to group results by type. Columns shows sibling folders beside the current listing. Grid loads supported local image thumbnails as they come into view and keeps an icon for offline files. Select a folder and choose **Calculate folder size** from **File actions** to measure its logical size.

The **Places** sidebar brings together Home, Downloads, your pinned folders, available OneDrive locations, and This PC. This PC lists drives, mapped shares, and devices reported by Windows. Network, Libraries, Gallery where available, and Recycle Bin open their Windows views. Drag the sidebar edge to resize it or use <kbd>F9</kbd> to collapse and reopen it. Narrow windows initially use a compact rail.

[Windows workspace validation and benchmark results](docs/benchmarks/2026-12-07-phase-7-workspace.md)

## Indexing and settings

Open **Manage folders** to add, remove, pause, resume, or retry individual locations. In the compact layout, find it under **Index actions**. Ready locations stay searchable while new ones scan or unavailable folders are retried. Pausing or rebuilding the index keeps the last published results available.

<details>
<summary><strong>Set the shortcut, appearance, or search scope</strong></summary>

Use **Shortcut** in the window or **Change shortcut** in the tray to save a new global hotkey. If the hotkey is unavailable, open Velocity with **Show search** in the tray.

Copy [config.example.toml](config.example.toml) to `config.toml` beside the executable for settings you want to manage by hand. Quit from the tray and relaunch after saving.

- **Locations** · Set absolute paths with `search.roots`, add whole drives with `drives.drives`, or filter out paths like `**/node_modules/**` with `excludes.patterns` and `excludes.enabled`.
- **Window** · Set `ui.theme` to `"light"` or `"dark"`, choose `ui.max_results` per page, and use `ui.placement = "active_monitor"` to open on the active window’s monitor. The default placement is `"last_position"`.
- **Keyboard** · Set the initial shortcut with `hotkey.key`. A shortcut saved in the app takes precedence.

Folder choices made in the UI are stored separately. For an offline location, check the path, connection, and permissions before selecting **Retry**. For a configuration error, choose **Edit config** and **Retry**, or **Search a folder for now** to use a temporary session.

</details>

<details>
<summary><strong>Use NTFS snapshots for whole drives</strong></summary>

The default index scans your chosen folders at startup and skips junctions. On a whole local NTFS drive, `search.ntfs_snapshots = true` can reuse a saved snapshot in `%LOCALAPPDATA%\Velocity\index` and replay changes from the drive journal. Velocity checks current directory access before serving restored results and falls back to folder indexing if it can’t read the volume or journal.

With NTFS journal indexing active, search can find a file by a previous filename after a verified rename within the same folder. The result shows the current filename and a **Previously named** label. Velocity keeps up to 256 previous names per drive for the current session and drops ambiguous names when they are reused or the journal can no longer verify them. Type, extension, and path filters apply to the current file.

Try `appeared in Downloads today` or `renamed this session`. An arrival is a file creation or verified move into a folder. An in-place edit leaves its arrival unchanged. Each result shows the event and its local time, and the window shows the observed range for each active NTFS drive. Observation starts with the live index and restarts after a gap such as a disconnected drive. Each drive retains up to 512 recent file events for this session.

</details>

<details>
<summary><strong>Connect the optional Everything backend</strong></summary>

Use this backend for Everything operators such as regex.

```powershell
cargo build --release --locked -p velocity-ui --features everything
```

Set `search.backend = 'everything'` in `config.toml`. Start Everything, then put a compatible `es.exe` beside Velocity or on `PATH`. You can also set `VELOCITY_ES_PATH` to the executable’s full path. The status area shows the executable in use and reports CLI or IPC failures.

</details>

## Benchmarks

### 80 ms p95 to paint results on a warm million-entry index

The native Windows build reached **76 ms median** and **80 ms p95** with its **30 ms** search delay. The benchmark measured from the final edit to the first correct results painted across **20 typing trials** on the development machine. [Read the method, full results, and reproduction commands](docs/benchmarks/2026-12-03-typing-debounce.md).

<details>
<summary><strong>Watch the 30 ms and 150 ms delay comparison</strong></summary>

<p align="center">
  <img src="docs/benchmarks/typing-before-after.gif" alt="Side-by-side typing experiment in which the 30 ms delay shows the correct result before the 150 ms control" width="720">
</p>

</details>

## Development

Velocity is a **Rust workspace** with a **Slint** desktop UI and a native Windows search provider.

- [**ui**](ui) owns the search window, global shortcut, tray, and Windows Shell actions.
- [**native**](native) handles filename and path matching, folder indexing, change monitoring, and NTFS snapshots.
- [**core**](core) contains shared search types, the provider interface, and configuration.
- [**Everything adapter**](es-cli) bridges the Everything CLI. [**mft**](mft) contains the experimental NTFS record parser.

```powershell
cargo test --locked --workspace --all-features
cargo clippy --locked -p velocity-everything --all-targets -- -D warnings
```

<details>
<summary><strong>Run the Windows desktop and accessibility checks</strong></summary>

```powershell
pwsh -NoProfile -File tools/verify-desktop-controls.ps1
pwsh -NoProfile -File tools/verify-desktop-controls.ps1 -Accessibility
```

[Portable ZIP verification](docs/standalone-search-verification.md) · [Portable build baseline](docs/benchmarks/2026-12-03-portable-baseline.md) · [Windows setup checks](docs/benchmarks/2026-12-04-phase-3-setup.md) · [Desktop and accessibility checks](docs/benchmarks/2026-12-04-phase-3-desktop.md)

</details>

---

<p align="center">
  <a href="https://github.com/Abhay-coding/Velocity">Star Velocity on GitHub</a> ·
  <a href="https://github.com/Abhay-coding/Velocity/issues">Report an issue or request a feature</a>
</p>
