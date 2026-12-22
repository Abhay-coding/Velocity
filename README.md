<h1 align="center">
  <img src="ui/assets/velocity.svg" width="72" alt=""><br>
  Velocity
</h1>

<p align="center">
  <strong>Keyboard-first file search and browsing for Windows</strong><br>
  Search local files, read PDFs and PowerPoint slides, and convert files offline in one window.
</p>

<p align="center">
  <a href="https://github.com/Abhay-coding/Velocity/releases/latest/download/Velocity-Windows-x64.exe"><img src="docs/download-windows.svg" width="332" alt="Download Velocity for Windows x64 (.exe)"></a><br>
  <sub>Latest stable release · Portable EXE · <a href="https://github.com/Abhay-coding/Velocity/releases/latest">Release notes and SHA-256</a></sub>
</p>

<p align="center">
  <a href="#get-started">Get started</a> ·
  <a href="#watch-velocity-in-action">Demo</a> ·
  <a href="#screenshots">Screenshots</a> ·
  <a href="#search-examples">Search examples</a> ·
  <a href="#performance">Benchmarks</a> ·
  <a href="docs/usage.md">User guide</a>
</p>

**New in [v0.4.1](https://github.com/Abhay-coding/Velocity/releases/tag/v0.4.1)** · Search shows the most recently modified files and folders first. New folder tabs use the same order and group items by date. Drag the divider beside a preview to give it more room.

[![Velocity showing date groups and a resizable PDF preview in the Studio folder](docs/screenshots/preview.png)](docs/screenshots/preview.png)

## Get started

1. [Download the Windows x64 EXE](https://github.com/Abhay-coding/Velocity/releases/latest/download/Velocity-Windows-x64.exe) and run it from a writable folder. The portable build saves settings beside the executable. It is unsigned, so Windows may show a publisher warning.
2. Choose a folder you know well. Once its local index is ready, type part of a filename.
3. Press <kbd>↓</kbd> to select a result, <kbd>Space</kbd> to preview it, or <kbd>Enter</kbd> to open it.

Use <kbd>Alt</kbd> + <kbd>Space</kbd> to bring up search from another app. If that shortcut is taken, check the active shortcut on Home or choose your own with the keyboard button.

**Upgrading?** Quit Velocity from the system tray, then replace the EXE in the same folder to keep your settings.

### Build from source

To run the latest code from `main`, use Git, the Rust MSVC toolchain, and Visual Studio C++ Build Tools on Windows x64.

```powershell
git clone https://github.com/Abhay-coding/Velocity.git
cd Velocity
cargo run --release --locked -p velocity-ui
```

[Packaging guide](docs/download.md) · [All releases](https://github.com/Abhay-coding/Velocity/releases)

## Watch Velocity in action

Type `studio`, open the folder with <kbd>Enter</kbd>, and select **Preview** to check the cover image. Press <kbd>Esc</kbd> from the file list to return to your query. Choose **Resume tab** to pick up where you left off.

<p align="center">
  <a href="https://github.com/Abhay-coding/Velocity/raw/refs/heads/main/docs/media/velocity-demo.mp4"><img src="docs/media/velocity-demo.gif" width="880" alt="A search for Studio opens a folder tab, previews Cover.png, switches to Compact, and restores the selected image."></a><br>
  <a href="https://github.com/Abhay-coding/Velocity/raw/refs/heads/main/docs/media/velocity-demo.mp4"><strong>Download the captioned walkthrough</strong></a> · MP4 · 21 seconds · No audio
</p>

## Screenshots

| Newest files and folders together | Wider document preview |
| --- | --- |
| [![A full-width file list grouped under Today, Yesterday, and earlier dates](docs/screenshots/date-groups.png)](docs/screenshots/date-groups.png) | [![Velocity with its PDF preview widened using the divider](docs/screenshots/resized-preview.png)](docs/screenshots/resized-preview.png) |

| Read a presentation | Convert a photo |
| --- | --- |
| [![Slide 2 of a PowerPoint deck inside Velocity](docs/screenshots/powerpoint.png)](docs/screenshots/powerpoint.png) | [![Convert and compress menu for a JPEG photo](docs/screenshots/convert.png)](docs/screenshots/convert.png) |

### Work from the file list

- **Read documents.** Select a local PDF, PPT or PPTX. Drag the divider to resize the pane. Use **Expand** to widen a document preview, **Reset size** to return to its default size, or **Close** to give the space back to the file list. The installed Microsoft viewer reloads at the new size, which can reset the page or slide position. Full navigation uses the installed Microsoft preview handlers. Without them, Velocity can show a first page, cover or text outline. [Preview details](docs/usage.md#document-previews)
- **Browse Windows locations.** Open This PC, Network, Libraries, Gallery where available, and the read-only Recycle Bin in the current tab. New tabs group files and folders under dates such as Today, Yesterday, and Last 7 days. Click a Details column header to change the sort order. Existing tabs keep their saved sort.
- **Act on a selection.** Right-click or press <kbd>Shift</kbd> + <kbd>F10</kbd> to copy a path, rename an item or add files to the Shelf. Ctrl+click to mark multiple files.

### Convert and compress offline

Choose **Convert & compress** from the file menu. Velocity shows the formats available for your selection and saves a separate copy beside the original.

| Start with | Create |
| --- | --- |
| One or more files | A verified ZIP archive |
| JPEG, PNG, BMP or WebP | JPEG, PNG, lossless WebP or a single-image PDF. Choose **Smaller JPEG** to compress a photo. |
| PDF | A PNG of the first page |
| UTF-8 text, Markdown, CSV or log file | An editable Word document with plain text paragraphs |

[Supported formats and limits](docs/usage.md#convert-and-compress) · [See the file menu](docs/screenshots/file-actions.png)

### Search and launch

| Home · Search by file type | Results · Inspect a match |
| --- | --- |
| [![Home with six file-type searches and favorite Windows folders](docs/screenshots/home.png)](docs/screenshots/home.png) | [![Search results for Studio with the folder path and Open in tab action](docs/screenshots/search-results.png)](docs/screenshots/search-results.png) |

| Compact · Keep the query in view | Light theme · Find an image |
| --- | --- |
| [![Compact launcher showing the Studio folder and its location](docs/screenshots/compact-layout.png)](docs/screenshots/compact-layout.png) | [![The Images shortcut finds Cover.png in the Studio folder in light mode](docs/screenshots/light-search.png)](docs/screenshots/light-search.png) |

**Compact** shrinks the window for a quick lookup. **Expand** restores its previous size. Opening a folder from Compact also restores the full layout.

## Search examples

Velocity indexes the folders you choose on your PC. Try these queries with the native search engine.

| Type | Find |
| --- | --- |
| `budget draft` | Names containing both words in either order |
| `"budget draft"` | Names containing the exact phrase |
| `ext:pdf;docx budget` | PDF and Word files with “budget” in the name |
| `folder: studio` | Folders whose names contain “studio” |
| `ext:pdf in:"Client Work" exclude:draft` | PDFs under Client Work with drafts excluded |

For a date filter, try `PDFs in Downloads modified last week`. Review the dates Velocity suggests, then press <kbd>Enter</kbd> to apply them. Save repeat searches for later.

### When you need more than a filename

- **Search inside files.** Use **Find in files** to locate a phrase in text or Markdown, or read text in screenshots with Windows OCR.
- **Compare files.** Browse previews with the arrow keys, verify duplicates, and distinguish hard links from separate copies.
- **Work across folders.** Split a tab into two panes, move or copy a selection, or keep references on the Shelf. Save the workspace to reopen its tabs and selections later.
- **Look inside archives.** Browse members and preview or extract individual files. Check [supported formats](docs/archive-capabilities.md).
- **Search a disconnected drive.** Catalog a folder while the drive is connected. Look up filenames offline and reopen a match when you reconnect it.

## Keyboard shortcuts

| In the unified window | Keys |
| --- | --- |
| Search commands | <kbd>Ctrl</kbd> + <kbd>K</kbd> |
| Filter the current folder | <kbd>Ctrl</kbd> + <kbd>F</kbd> |
| Edit the folder address | <kbd>Ctrl</kbd> + <kbd>L</kbd> |
| Open file actions | <kbd>Shift</kbd> + <kbd>F10</kbd> |
| Toggle the preview pane | <kbd>Alt</kbd> + <kbd>P</kbd> |
| Open, switch, or close a tab | <kbd>Ctrl</kbd> + <kbd>T</kbd> / <kbd>Tab</kbd> / <kbd>W</kbd> |
| Switch between split panes | <kbd>F6</kbd> |
| Collapse or expand the folder sidebar | <kbd>F9</kbd> |

[More shortcuts, settings, and PowerShell examples](docs/usage.md)

## Performance

In an earlier Windows benchmark with **one million entries** in a warm, idle index, the first correct results appeared **76 ms** after the final keystroke at the median and **80 ms** at p95. The test measured 20 typing trials with a 30 ms delay. These figures predate the unified window.

[Benchmark method and raw results](docs/benchmarks/2026-12-03-typing-debounce.md) · [Preview measurements](docs/benchmarks/2026-12-07-phase-6-preview.md)

## Development

Velocity uses Rust and Slint. Start in [ui](ui) for desktop behavior, [native](native) for Windows indexing, or [core](core) for shared search types. The repository also includes an [Everything adapter](es-cli) and an [NTFS parser](mft).

Run the test suite and desktop checks from a Windows PowerShell session in the repository root.

```powershell
cargo test --locked --workspace --all-features
pwsh -NoProfile -File tools/verify-desktop-controls.ps1
```

[File operations](docs/phase-8-file-tools.md) · [Content search and offline catalogs](docs/phase-9-content-discovery.md) · [Brand assets](docs/brand.md) · [Third-party notices](THIRD-PARTY-NOTICES.md)

[Report a bug or suggest a workflow](https://github.com/Abhay-coding/Velocity/issues). Include your Windows version, the Velocity release or commit, and the steps to reproduce the issue. Replace private filenames and paths with examples.
