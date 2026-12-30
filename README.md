<h1 align="center">
  <img src="ui/assets/velocity.svg" width="96" alt=""><br>
  Velocity
</h1>

<p align="center">
  <strong>Type what you remember. There it is.</strong><br>
  Find, preview and manage every file on your Windows PC in one fast window.
</p>

<p align="center">
  <a href="#get-started"><img src="docs/media/velocity-demo.webp" width="100%" alt="The Velocity film, one continuous shot. A laptop opens in the dark, Alt and Space light up and Velocity appears: every file on your PC, two keys away. Typing budgt, with a letter missing, still finds the budget files. The camera flies over 1,000,000 points of light, one for each file, searched in 7 ms. Space looks inside a PDF, a photo and a spreadsheet. A file is copied between two folders side by side. A ZIP opens like a folder. The theme changes from dark to light, and the laptop closes."></a>
</p>

<p align="center">
  <a href="https://github.com/Abhay-coding/Velocity/releases/latest/download/Velocity-Windows-x64.exe"><img src="docs/download-windows.svg" width="332" alt="Download Velocity for Windows x64 (.exe)"></a><br>
  <sub>One file, no installer · Windows x64 · <a href="https://github.com/Abhay-coding/Velocity/releases/latest">What is new and SHA-256</a></sub>
</p>

<p align="center">
  <a href="#get-started">Get started</a> ·
  <a href="#what-you-can-do">What you can do</a> ·
  <a href="#the-numbers">The numbers</a> ·
  <a href="#all-features">All features</a> ·
  <a href="#shortcuts">Shortcuts</a> ·
  <a href="#questions">Questions</a> ·
  <a href="docs/usage.md">User guide</a>
</p>

## Why Velocity

- **You don't need the exact name.** Type `sunset photos from last week` or half a word, even with a typo.
- **You see a file before you open it.** Photos, PDFs, slides, spreadsheets, code, music and video.
- **It feels familiar.** Folders, tabs, right-click and the keys you know from File Explorer.
- **It stays private.** Your files, file names and searches never leave your PC.

## Get started

1. **[Download Velocity](https://github.com/Abhay-coding/Velocity/releases/latest/download/Velocity-Windows-x64.exe)** and put it in a folder of its own. Settings are saved beside it.
2. **Open it.** Velocity lists the file names on the built-in drives by itself. You don't choose a folder, and the list stays on your PC.
3. **Type.** Then press <kbd>↓</kbd> to select, <kbd>Space</kbd> to look and <kbd>Enter</kbd> to open.

From then on, <kbd>Alt</kbd> + <kbd>Space</kbd> brings Velocity up from any app. After you quit it, press the <kbd>Windows</kbd> key and type `Velocity` to open it again.

> [!NOTE]
> The app is not signed yet, so Windows may show a warning about an unknown publisher. You can compare the file with the SHA-256 on the [release page](https://github.com/Abhay-coding/Velocity/releases/latest).
>
> **Updating?** Quit Velocity from the icon near the clock, then replace the old file with the new one in the same folder. Your settings stay.

## What you can do

### Find it with your own words

[![Search results for sunset with the filters Images and Modified last week, and the first photo shown beside the list](docs/screenshots/search.webp)](docs/screenshots/search.webp)

Write what you remember. Velocity turns it into filters that you can remove with one click.

| Type this | And you get |
| --- | --- |
| `sunset photos from last week` | Pictures from last week with “sunset” in the name |
| `invoice pdfs larger than 10 MB` | Big PDFs with “invoice” in the name |
| `large videos on the D drive` | What fills up that drive |
| `budgt` | “Budget”, because typing mistakes are forgiven |
| `"budget draft"` | Exactly these words, in this order |
| `ext:pdf in:"Client Work" exclude:draft` | Exact filters, if you like them |

It can also look **inside** documents, PDFs, slides, spreadsheets and archives once you turn that on, and find files by **meaning**: “car repair” also finds “the automobile was fixed”. [Everything search understands](docs/intelligent-search.md)

### See it before you open it

[![A PDF shown beside a list of files, with page and zoom buttons](docs/screenshots/preview.webp)](docs/screenshots/preview.webp)

Read PDFs, flip through slides, check a spreadsheet, zoom into a photo or play a video, right beside the list. Press <kbd>Space</kbd> for a large floating view. You don't need Microsoft Office for it. [About previews](docs/usage.md#previews)

### Every photo at a glance

[![A folder of photos shown as large thumbnails](docs/screenshots/thumbnails.webp)](docs/screenshots/thumbnails.webp)

Show pictures as large thumbnails, or switch to details, small icons, columns or tiles. Folders, documents, music and archives have their own colorful icons, so you can tell them apart without reading.

### Browse an Android phone over USB

[![The camera folder of an Android phone with six chosen photos and the progress of the copy](docs/screenshots/phone.webp)](docs/screenshots/phone.webp)

Connect an Android phone with a USB cable to browse its folders and copy photos to your PC. You can also use a compatible KDE Connect installation to send local files to a paired device or hand off browsing to KDE Connect. [Phones in detail](docs/file-management.md#phones) · [Paired devices](docs/usage.md#web-bookmarks-and-paired-devices)

### Web collections and temporary search

Open **Web bookmarks** from Places to keep links in local collections, switch between list and cards, or move your collection to another PC with TOML import and export. **Temporary Search** in the command palette opens a folder in a separate session with an in-memory index, bookmarks, and workspace history. [Workspace guide](docs/usage.md) · [Guía en español](README.es.md)

### Open ZIP, 7z and RAR like folders

[![The files inside a ZIP archive, listed like a normal folder](docs/screenshots/archive.webp)](docs/screenshots/archive.webp)

Look inside, preview a file and take out only what you need. Making an archive is just as easy, with a password or in parts if you want.

<details>
<summary><strong>See the Compress window</strong></summary>
<br>

[![The Compress window with a name, the formats ZIP, 7z and tar.zst, three compression levels, a password and parts](docs/screenshots/compress.webp)](docs/screenshots/compress.webp)

</details>

[Formats, passwords and measured results](docs/archive-capabilities.md)

### Work in two folders at once

[![Two folders open side by side](docs/screenshots/split-panes.webp)](docs/screenshots/split-panes.webp)

Put two folders next to each other and drag files across. Keep more folders open in tabs. Copies can be paused, continued and undone, and nothing is replaced until you say so. [How copying, tags and renaming work](docs/file-management.md)

### Dark, light, or like Windows

| Dark | Light |
| --- | --- |
| [![The home page in the dark theme](docs/screenshots/home.webp)](docs/screenshots/home.webp) | [![The home page in the light theme](docs/screenshots/home-light.webp)](docs/screenshots/home-light.webp) |

Velocity can follow the theme and accent color of Windows. High contrast, larger text and reduced motion work too, and on Windows 11 you can turn on glass. Every choice is in **Settings**, also the buttons above your files, the keys and the two-finger swipe that goes back.

<sub>The film and the pictures show Velocity's own interface with made-up files.</sub>

## The numbers

<p align="center">
  <img src="docs/media/numbers.webp" width="100%" alt="7 milliseconds to search 1,000,000 files and folders. 0.24 seconds to get 622,515 files ready after a start. 0.4 seconds from the click to an open window. 0 files uploaded. 0.2 seconds to show a 24 megapixel photo. 0.8 seconds to list the first 48 files on a phone. 10 seconds to pack 330 MB as 7z, where 7-Zip took 39. 49 MB for the whole app.">
</p>

A blink of an eye takes a few hundred milliseconds. These are real measurements, in plain words:

| What happens | How long it takes | What that means |
| --- | --- | --- |
| Search 1,000,000 files and folders | **7 ms** for one common word, 2 ms for two words | Results keep up with your typing |
| Start Velocity with 622,515 files | **0.24 s** until you can search, 1.2 s the very first time | Ready when you are |
| Open the window | **0.4 s**, using 174 MB of memory | It can stay open all day |
| Show a PDF with 14 pages | **0.4 s**, then 3 ms when you come back to it | You can flip through files |
| Show a photo with 24 megapixels | **0.2 s**, then 1 ms | The same for large photos |
| List a phone folder with 1,158 files | First files after **0.8 s**, all after 12 s, next time 0.1 s | You can start choosing at once |
| Copy from a phone over USB | **37 MB** every second | About nine photos of 4 MB per second |
| Unpack a ZIP with 5,002 small files | **1.5 s**. Windows `tar` 2.3 s, 7-Zip 3.7 s | Less waiting for downloads |
| Pack 330 MB as 7z | **10 s** for 88 MB. 7-Zip 39 s for 85 MB | Four times as fast, a little larger |

<details>
<summary><strong>How this was measured, and where Velocity is slower</strong></summary>
<br>

All tests ran in December 2026 on one Windows 11 PC with an SSD, a 20-thread processor and 16 GB of memory. Your PC will give other numbers. The files were already in the Windows file cache, so the first start after a reboot takes longer. The search times are the middle value of repeated searches in a loaded index, without the short pause after your last key. The phone was a Samsung Galaxy S24+.

- 7-Zip was faster with one large 7z file: 0.4 s against 0.6 s in Velocity.
- 7z archives packed with the older PPMd method are much slower in Velocity: 16.8 s against 2.5 s.
- 7-Zip makes 7z files up to 6 percent smaller.
- After a start, Velocity checks its saved list in the background. For 622,515 files that took 1.6 s.

Details: [search](docs/benchmarks/2026-12-23-intelligent-search.md) · [typing](docs/benchmarks/2026-12-03-typing-debounce.md) · [start](docs/benchmarks/2026-12-25-startup-indexing.md) · [previews](docs/benchmarks/2026-12-23-previews.md) · [archives](docs/archive-capabilities.md#measured-results) · [large folders](docs/benchmarks/2026-12-23-file-management.md) · [phones](docs/file-management.md#phones)

</details>

## All features

<details open>
<summary><strong>Find</strong></summary>

| | |
| --- | --- |
| **Plain words** | Names, kinds, dates, sizes and places in one sentence, with typing mistakes forgiven |
| **Text inside files** | PDFs, slides, spreadsheets, documents, books, notes and code. Off until you choose a folder |
| **By meaning** | Finds the same thing said in other English words. No graphics card and no download needed |
| **Inside archives** | Shows files such as `photos.zip › beach.jpg` among the results. Off until you choose a folder |
| **Text in screenshots** | Reads pictures with the text recognition built into Windows |
| **Unplugged drives** | Remembers the names on a drive, so you can look them up later |
| **Saved searches** | Keeps the words, filters and order. “Last week” always means last week |

</details>

<details open>
<summary><strong>Look</strong></summary>

| | |
| --- | --- |
| **Preview** | Photos, PDFs, Word, Excel and PowerPoint files, Markdown, code, archives, music and video |
| **Quick Look** | <kbd>Space</kbd> opens a floating window, and the arrow keys move to the next file |
| **Views** | Details, large thumbnails, icons in several sizes, tiles and columns |

</details>

<details open>
<summary><strong>Organize</strong></summary>

| | |
| --- | --- |
| **Tabs and two folders** | Side by side, and they come back at the next start |
| **Safe copies** | Pause, continue, retry and undo. Replaced files go to the Recycle Bin |
| **Undo a delete** | <kbd>Ctrl</kbd> + <kbd>Z</kbd> brings files back from the Recycle Bin |
| **USB drives** | Eject them from the sidebar when nothing uses them |
| **Rename many files** | See all new names first, then undo them together if you change your mind |
| **Tags and favorites** | Mark files from different folders and find them in one place |
| **Shelf** | Collect files from anywhere, then use them together |
| **Identical files** | Finds true copies by comparing their content, and always keeps one |
| **Folder sizes** | Shows what takes up space |
| **Properties** | What takes the space, checksums, signatures and who may open a file, in one window |
| **Clean up** | [Finds temporary files and caches](docs/usage.md#clean-up-this-pc), shows them first and deletes only what you ticked |
| **Hidden items** | <kbd>Ctrl</kbd> + <kbd>H</kbd> shows or hides them |

</details>

<details open>
<summary><strong>Pack, convert and connect</strong></summary>

| | |
| --- | --- |
| **Open archives** | ZIP, 7z, RAR, tar, ISO, CAB and more, also with a password or in parts |
| **Make archives** | ZIP, 7z or tar.zst, with a password or in parts. Add files to a ZIP you already have |
| **Smaller files** | [Convert and compress](docs/usage.md#convert-and-compress) photos, PDFs and text, always as a separate copy |
| **Phones and USB sticks** | Appear in the sidebar when you plug them in |
| **Full Windows menu** | Everything other programs add to a right-click, under **More options** |
| **File Explorer menu** | [Extract and compress](docs/usage.md#use-the-file-explorer-menu) with a right-click in File Explorer, if you turn it on |
| **Your file explorer** | [Folders, drives and <kbd>Windows</kbd> + <kbd>E</kbd> open in Velocity](docs/usage.md#make-velocity-your-file-explorer), if you say yes. One switch puts it back |
| **Start menu and desktop icon** | Opens Velocity again after you quit it. It adds itself to the Start menu once, and the desktop icon is off until you turn it on |
| **Start with Windows** | Waits near the clock, so the first search is ready. Off until you turn it on |

</details>

## Shortcuts

| Do this | Press |
| --- | --- |
| Open Velocity from any app | <kbd>Alt</kbd> + <kbd>Space</kbd> |
| Look at a file, or open it | <kbd>Space</kbd> / <kbd>Enter</kbd> |
| Find any command by name | <kbd>Ctrl</kbd> + <kbd>K</kbd> |
| Copy, cut, paste, undo | <kbd>Ctrl</kbd> + <kbd>C</kbd> / <kbd>X</kbd> / <kbd>V</kbd> / <kbd>Z</kbd> |
| Rename, or delete to the Recycle Bin | <kbd>F2</kbd> / <kbd>Delete</kbd> |
| New tab, next tab, close tab | <kbd>Ctrl</kbd> + <kbd>T</kbd> / <kbd>Tab</kbd> / <kbd>W</kbd> |
| Settings | <kbd>Ctrl</kbd> + <kbd>,</kbd> |

<details>
<summary><strong>More shortcuts</strong></summary>

| Do this | Press |
| --- | --- |
| Filter the open folder | <kbd>Ctrl</kbd> + <kbd>F</kbd> |
| Type a folder address | <kbd>Ctrl</kbd> + <kbd>L</kbd> |
| Show or hide the preview | <kbd>Alt</kbd> + <kbd>P</kbd> |
| Go to the other folder of a split tab | <kbd>F6</kbd> |
| Make the sidebar small or wide | <kbd>F9</kbd> |
| Show hidden items | <kbd>Ctrl</kbd> + <kbd>H</kbd> |
| Tag the selected files | <kbd>Alt</kbd> + <kbd>T</kbd> |
| Properties | <kbd>Alt</kbd> + <kbd>Enter</kbd> |
| Open the file menu | <kbd>Shift</kbd> + <kbd>F10</kbd> |

</details>

You can change most of them. [All shortcuts and PowerShell examples](docs/usage.md)

## Questions

<details>
<summary><strong>Does it send anything to the internet?</strong></summary>
<br>

No file names, no contents and no searches. Search, previews, text recognition and conversions all run on your PC, without an online service or a language model.

</details>

<details>
<summary><strong>Does it replace File Explorer?</strong></summary>
<br>

It runs beside it. Files you copy in one can be pasted in the other, and you can drag between them.

</details>

<details>
<summary><strong>Do I need a strong PC or a graphics card?</strong></summary>
<br>

No. All searching, also by meaning, runs on an ordinary processor. There is nothing extra to download.

</details>

<details>
<summary><strong>Does it work with an iPhone?</strong></summary>
<br>

It was only tested with an Android phone, a Samsung Galaxy S24+.

</details>

<details>
<summary><strong>How do I remove it?</strong></summary>
<br>

Turn off **Open folders in Velocity**, **Start with Windows** and the **File Explorer menu** in Settings if you used them. Turn off **Start menu** and **Desktop icon** there too, quit Velocity and delete its folder. The saved lists are in `%LOCALAPPDATA%\Velocity`, which you can delete too.

</details>

## For developers

Velocity is written in Rust, and its window is made with Slint. To build it you need Git, the Rust MSVC toolchain and the Visual Studio C++ Build Tools on Windows x64.

```powershell
git clone https://github.com/Abhay-coding/Velocity.git
cd Velocity
cargo run --release --locked -p velocity-ui
```

<details>
<summary><strong>Folders and tests</strong></summary>
<br>

Start in [ui](ui) for the app, [native](native) for the Windows index or [core](core) for shared search types. There is also an [Everything adapter](es-cli) and an [NTFS parser](mft).

Run the tests in PowerShell from the main folder:

```powershell
cargo test --locked --workspace --all-features
pwsh -NoProfile -File tools/verify-desktop-controls.ps1
```

[Packaging](docs/download.md) · [File operations](docs/phase-8-file-tools.md) · [Content search and offline catalogs](docs/phase-9-content-discovery.md) · [Brand assets](docs/brand.md)

</details>

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev)

Found a bug or have an idea? [Tell us here](https://github.com/Abhay-coding/Velocity/issues). Say which version of Windows and Velocity you use and how to make it happen, and replace private file names with examples.

[Third-party notices](THIRD-PARTY-NOTICES.md) · [All releases](https://github.com/Abhay-coding/Velocity/releases)
