<h1 align="center">
  <img src="ui/assets/velocity.svg" width="96" alt=""><br>
  Velocity
</h1>

<p align="center">
  <strong>You saved it somewhere. Find it in a few letters.</strong><br>
  Keyboard-first file search, preview and browsing for Windows, in one fast window.
</p>

<p align="center">
  <a href="#get-started"><img src="docs/media/velocity-demo.webp" width="100%" alt="Velocity launch film. File names rush past and fold into the Velocity mark. Typing aurora narrows the results, the cover image opens in the preview pane, two folders sit side by side, and the window switches from dark to light."></a>
</p>

<p align="center">
  <a href="https://github.com/Abhay-coding/Velocity/releases/latest/download/Velocity-Windows-x64.exe"><img src="docs/download-windows.svg" width="332" alt="Download Velocity for Windows x64 (.exe)"></a><br>
  <sub>Portable, no installer · Windows x64 · <a href="https://github.com/Abhay-coding/Velocity/releases/latest">Release notes and SHA-256</a></sub>
</p>

<p align="center">
  <a href="#get-started">Get started</a> ·
  <a href="#what-it-does">What it does</a> ·
  <a href="#search-examples">Search examples</a> ·
  <a href="#keyboard-shortcuts">Shortcuts</a> ·
  <a href="#performance">Performance</a> ·
  <a href="docs/usage.md">User guide</a>
</p>

> [!NOTE]
> **New in 0.10:** Plug in an Android phone and [open it like a folder](docs/file-management.md#phones). Files, folders and drives have colorful icons, pictures can be shown as large thumbnails, and search is ready right after the start. There is also a [Settings page](docs/usage.md#settings), an option to start with Windows, and **Open with** and **Properties** in the right-click menu.
>
> The download button gives you the latest [published release](https://github.com/Abhay-coding/Velocity/releases/latest).

## Get started

1. **[Download the EXE](https://github.com/Abhay-coding/Velocity/releases/latest/download/Velocity-Windows-x64.exe)** and run it from a folder you can write to. Settings are saved beside it. The build is unsigned, so Windows may show a publisher warning.
2. **Choose a folder** you know well and wait for its local index to be ready.
3. **Type part of a name.** Press <kbd>↓</kbd> to select, <kbd>Space</kbd> to preview and <kbd>Enter</kbd> to open.

Press <kbd>Alt</kbd> + <kbd>Space</kbd> to bring Velocity up from any app. If another app already uses that shortcut, choose your own with the keyboard button.

**Upgrading?** Quit Velocity from the system tray, then replace the EXE in the same folder to keep your settings.

## What it does

### Finds the file while you type

[![Results for aurora, with the cover image selected and its details beside the list](docs/screenshots/search-results.png)](docs/screenshots/search-results.png)

Velocity indexes the folders you choose, on your PC. The newest matches come first. Narrow them by file type, folder or date, or write `ext:pdf in:"Client Work"` and keep going.

### Shows it before you open it

[![A folder with an image open in the preview pane](docs/screenshots/preview.png)](docs/screenshots/preview.png)

[![A PDF open in the floating Quick Look window with page and zoom controls](docs/screenshots/quick-look.png)](docs/screenshots/quick-look.png)

Read PDFs, slides, Office files, code and archives, look closely at photos, and play video and audio without leaving the list. Press <kbd>Space</kbd> for a floating Quick Look window. It works without Microsoft Office. [Preview details](docs/usage.md#previews)

### Works across folders

[![Two folders open side by side](docs/screenshots/split-panes.png)](docs/screenshots/split-panes.png)

Open folders in tabs, split a tab into two panes, and copy or move files between them. Collect files from different places on the Shelf, then save the workspace to return to it later. [See how transfers, tags, batch rename and the Recycle Bin work](docs/file-management.md).

### Looks right in dark and light

| Dark | Light |
| --- | --- |
| [![Home in the dark theme](docs/screenshots/home.png)](docs/screenshots/home.png) | [![Home in the light theme](docs/screenshots/light-home.png)](docs/screenshots/light-home.png) |

Velocity can follow the Windows theme and accent color. It also supports high contrast, larger text and reduced motion.

<sub>The film and screenshots show Velocity's interface with sample files.</sub>

### And when a filename is not enough

| You want to | Velocity can |
| --- | --- |
| Find a phrase | Search inside text and Markdown, and read text in screenshots with Windows OCR |
| Clear out copies | Verify duplicates and tell hard links from separate copies |
| Get photos off your phone | [Open an Android phone](docs/file-management.md#phones) like a folder, then copy or drag files to your PC. Nothing on the phone is changed |
| Open an archive | Browse ZIP, 7z, RAR, tar and more like a folder. Preview, extract or drag out only the files you need, also with a password or in parts ([supported formats](docs/archive-capabilities.md)) |
| Find a file inside an archive | Turn on [archive search](docs/archive-capabilities.md#search-inside-archives) for a folder and see `photos.zip › beach.jpg` among the results |
| Make an archive | [Compress files and folders](docs/archive-capabilities.md#create-archives) to ZIP, 7z or tar.zst, with a password or in parts, and add files to a ZIP |
| Work from File Explorer | [Extract and compress from its right-click menu](docs/usage.md#use-the-file-explorer-menu), which you can turn on and off |
| Send a smaller file | [Convert and compress](docs/usage.md#convert-and-compress) photos, PDFs and text offline, always as a separate copy |
| Search an unplugged drive | Catalog it while connected and look up its filenames later |

## Search examples

Velocity indexes the folders you choose on your PC. Try these queries with the native search engine.

| Type | Find |
| --- | --- |
| `budget draft` | Names containing both words in either order |
| `"budget draft"` | Names containing the exact phrase |
| `ext:pdf;docx budget` | PDF and Word files with “budget” in the name |
| `folder: studio` | Folders whose names contain “studio” |
| `ext:pdf in:"Client Work" exclude:draft` | PDFs under Client Work with drafts excluded |

Or describe it: `PDFs in Downloads from last week`, `videos larger than 200 MB`. Velocity turns the words into filters you can remove with a click, forgives typing mistakes and works without an online service. Searching inside documents, PDFs, slides, spreadsheets and text is available when you turn it on.

[Everything search understands](docs/intelligent-search.md)

## Keyboard shortcuts

| In the unified window | Keys |
| --- | --- |
| Search commands | <kbd>Ctrl</kbd> + <kbd>K</kbd> |
| Filter the current folder | <kbd>Ctrl</kbd> + <kbd>F</kbd> |
| Edit the folder address | <kbd>Ctrl</kbd> + <kbd>L</kbd> |
| Copy, cut, paste, undo | <kbd>Ctrl</kbd> + <kbd>C</kbd> / <kbd>X</kbd> / <kbd>V</kbd> / <kbd>Z</kbd> |
| Rename, or delete to the Recycle Bin | <kbd>F2</kbd> / <kbd>Delete</kbd> |
| Open file actions | <kbd>Shift</kbd> + <kbd>F10</kbd> |
| Toggle the preview pane | <kbd>Alt</kbd> + <kbd>P</kbd> |
| Open, switch, or close a tab | <kbd>Ctrl</kbd> + <kbd>T</kbd> / <kbd>Tab</kbd> / <kbd>W</kbd> |
| Switch between split panes | <kbd>F6</kbd> |
| Collapse or expand the folder sidebar | <kbd>F9</kbd> |
| Show hidden items | <kbd>Ctrl</kbd> + <kbd>H</kbd> |
| Properties of the selected items | <kbd>Alt</kbd> + <kbd>Enter</kbd> |
| Settings | <kbd>Ctrl</kbd> + <kbd>,</kbd> |

[More shortcuts, settings, and PowerShell examples](docs/usage.md)

## Performance

**76 ms** at the median and **80 ms** at p95, from the final keystroke to the first correct results in an index of **one million entries**.

This is an earlier Windows benchmark of 20 typing trials on a warm, idle index with a 30 ms typing delay. It was measured before the unified window. [Method and raw results](docs/benchmarks/2026-12-03-typing-debounce.md) · [Preview measurements](docs/benchmarks/2026-12-23-previews.md)

## Build from source

You need Git, the Rust MSVC toolchain and Visual Studio C++ Build Tools on Windows x64.

```powershell
git clone https://github.com/Abhay-coding/Velocity.git
cd Velocity
cargo run --release --locked -p velocity-ui
```

[Packaging guide](docs/download.md) · [All releases](https://github.com/Abhay-coding/Velocity/releases)

## Development

Velocity uses Rust and Slint. Start in [ui](ui) for desktop behavior, [native](native) for Windows indexing, or [core](core) for shared search types. The repository also includes an [Everything adapter](es-cli) and an [NTFS parser](mft).

Run the test suite and desktop checks from a Windows PowerShell session in the repository root.

```powershell
cargo test --locked --workspace --all-features
pwsh -NoProfile -File tools/verify-desktop-controls.ps1
```

[File operations](docs/phase-8-file-tools.md) · [Content search and offline catalogs](docs/phase-9-content-discovery.md) · [Brand assets](docs/brand.md) · [Third-party notices](THIRD-PARTY-NOTICES.md)

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev)

[Report a bug or suggest a workflow](https://github.com/Abhay-coding/Velocity/issues). Include your Windows version, the Velocity release or commit, and the steps to reproduce the issue. Replace private filenames and paths with examples.
