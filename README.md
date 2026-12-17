<h1 align="center">
  <img src="ui/assets/velocity.svg" alt="" width="96"><br>
  Velocity
</h1>

<p align="center">
  <strong>Find the file you need, then get back to what you were doing.</strong><br>
  Keyboard-first search, previews, and a split-pane workspace for Windows.
</p>

<p align="center">
  <a href="https://github.com/Abhay-coding/Velocity/releases/latest/download/Velocity-Windows-x64.exe"><img src="docs/download-windows.svg" width="332" alt="Download Velocity for Windows x64 (.exe)"></a><br>
  <sub>Portable .exe · No installation required · <a href="https://github.com/Abhay-coding/Velocity/releases/latest">Release notes and SHA-256</a></sub>
</p>

<p align="center">
  <a href="#watch-velocity-in-action"><strong>Watch the demo</strong></a> ·
  <a href="#get-started">Get started</a> ·
  <a href="docs/usage.md">User guide</a> ·
  <a href="#performance">Benchmarks</a> ·
  <a href="https://github.com/Abhay-coding/Velocity/issues">Feedback</a>
</p>

Press <kbd>Alt</kbd> + <kbd>Space</kbd> from any app to search the folders you choose. Type part of a filename, compare results with <kbd>Space</kbd>, and open the right one with <kbd>Enter</kbd>. Velocity's default index runs on your PC.

## Watch Velocity in action

https://github.com/user-attachments/assets/2654ef10-d7ea-4727-b3df-9b975c0ea16d

See **Alt+Space** launch search, find a phrase inside a file, and work across split panes. The demo ends with three steps for your first search.

Music excerpt from *Happy Beats / Business Moves Vol. 10* by [Sascha Ende](https://ende.app/en), under [CC BY 4.0](https://ende.app/en/standard-license).

## What you can do

| When you want to… | Try this |
| --- | --- |
| Find a file you half remember | Type part of the name, or try `PDFs in Downloads modified last week` and apply the suggested filters. Save a search to run it again later. |
| Find a phrase inside a file or screenshot | Open **Find in files** and choose a folder. Search text and Markdown for a matching line, or use Windows OCR to find text in images and see the source. |
| Compare two versions or sort out copies | Preview results with <kbd>Space</kbd>. Find verified duplicates and see which paths are hard links to the same file. |
| Work with two folders or open a ZIP | Use Workspace tabs and split panes. Browse, preview, and extract archive members. Move or copy files across panes with verification and session undo where supported. |
| Find a file on an unplugged drive | Catalog a folder while the drive is connected. Look up its filenames later and reopen a match when the same drive returns. |

## Get started

[Download Velocity for Windows x64](https://github.com/Abhay-coding/Velocity/releases/latest/download/Velocity-Windows-x64.exe), save it in a writable folder, and double-click **Velocity-Windows-x64.exe**. Velocity saves settings beside the executable. This build is unsigned, so Windows may show a publisher warning.

<details>
<summary><strong>Build from source</strong></summary>

On Windows x64 with Git, the Rust MSVC toolchain, and Visual Studio C++ Build Tools:

```powershell
git clone https://github.com/Abhay-coding/Velocity.git
cd Velocity
cargo run --release --locked -p velocity-ui
```

[Build a portable ZIP or local installer](docs/download.md)

</details>

1. Choose a folder you use often and let Velocity index it.
2. Type part of a filename. Press <kbd>↓</kbd> to select a match, <kbd>Space</kbd> to preview it, or <kbd>Enter</kbd> to open it.
3. Press <kbd>Esc</kbd> to hide Velocity in the tray. Press <kbd>Alt</kbd> + <kbd>Space</kbd> to bring it back, or change the shortcut in the app.

## Performance

In a Windows test with a warm, million-entry filename index, Velocity painted the first correct results in **76 ms median** and **80 ms p95** across 20 typing trials. [Benchmark setup and results](docs/benchmarks/2026-12-03-typing-debounce.md)

## Explore further

- [User guide](docs/usage.md) for filters, shortcuts, Workspace, and settings.
- [The Velocity mark](docs/brand.md) and what its two shapes mean.
- [Archive format support](docs/archive-capabilities.md) and [file tools validation](docs/phase-8-file-tools.md).
- [Content search validation](docs/phase-9-content-discovery.md) for OCR, related search, duplicate review, and offline drive catalogs.
- [Report a bug or share a workflow](https://github.com/Abhay-coding/Velocity/issues). For a search or file operation that went wrong, include the steps and what you expected to happen.

## Development

Velocity uses Rust and Slint. The desktop app lives in [ui](ui), the Windows file index in [native](native), and the shared search types in [core](core). The workspace also includes an optional [Everything adapter](es-cli) and the [NTFS parser](mft).

```powershell
cargo test --locked --workspace --all-features
pwsh -NoProfile -File tools/verify-desktop-controls.ps1
```
