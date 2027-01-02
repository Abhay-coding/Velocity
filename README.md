<h1 align="center">
  <img src="ui/assets/velocity.svg" width="96" alt=""><br>
  Velocity
</h1>

<p align="center">
  <strong>Type what you remember. There it is.</strong><br>
  Find, preview and manage every file on your Windows PC in one fast window.
</p>

<p align="center">
  <a href="#get-started"><img src="docs/media/velocity-demo.webp" width="100%" alt="The Velocity film. A storm of photos and documents spins through the dark: where did that file go? The files fly into their places in one window. Photos scroll by under Today, Last 7 days and Last 30 days, and the window turns to show that every folder keeps its own look. Typing sunst, with a letter missing, still finds the sunset photos, and Space opens the first one large. The view flies into the sun and out to a window that splits four ways. Photos drop into a drawer, and a document lands in a bin as a paper ball. Everything spins together and becomes the Velocity logo."></a><br>
  <sub><a href="docs/media/velocity-demo.mp4">Watch it with sound</a></sub>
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
  <a href="docs/usage.md">User guide</a> ·
  <a href="README.es.md">Español</a>
</p>

## Why Velocity

- **You don't need the exact name.** Type `sunset photos from last week` or half a word, even with a typo.
- **You don't need the right folder.** Search the open folder or the whole PC from the same box.
- **You see a file before you open it.** Photos, PDFs, slides, spreadsheets, code, music and video.
- **Every folder looks the way you left it.** Photos as large pictures, downloads as a list with dates and sizes.
- **It feels familiar.** Folders, tabs, right-click and the keys you know from File Explorer.
- **It stays private.** Your files, file names and searches never leave your PC.

> [!TIP]
> **New in 0.14.0:** choose files for other apps in Velocity. Click **Upload**, **Open** or **Save As** in another app and your own folders, views and search come up instead of the Windows dialog, if you turn it on. You can also show a file in its folder from the right-click menu of Windows. [See everything new](https://github.com/Abhay-coding/Velocity/releases/tag/v0.14.0)

## Get started

1. **[Download Velocity](https://github.com/Abhay-coding/Velocity/releases/latest/download/Velocity-Windows-x64.exe)** and put it in a folder of its own. Settings are saved beside it. Later versions update it: open the new download and choose **Update**.
2. **Open it.** Velocity lists the file names on the built-in drives by itself. You don't choose a folder, and the list stays on your PC.
3. **Type.** Then press <kbd>↓</kbd> to select, <kbd>Space</kbd> to look and <kbd>Enter</kbd> to open.

A short tour with made-up files shows the rest. From then on, <kbd>Alt</kbd> + <kbd>Space</kbd> brings Velocity up from any app. After you quit it, press the <kbd>Windows</kbd> key and type `Velocity` to open it again.

> [!NOTE]
> The app is not signed yet, so Windows may show a warning about an unknown publisher. You can compare the file with the SHA-256 on the [release page](https://github.com/Abhay-coding/Velocity/releases/latest).
>
> **Updating?** Open the new download and choose **Update**. Velocity replaces the old file and opens again, with your settings. If your version is 0.12.0 or older, also quit it from the icon near the clock.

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

### Search from any folder

[![A search for launch inside the Aurora folder, with the switch between This folder and Everywhere above the results](docs/screenshots/search-folder.webp)](docs/screenshots/search-folder.webp)

Press <kbd>Ctrl</kbd> + <kbd>E</kbd> and type. The results take the place of the files, and <kbd>Esc</kbd> brings the folder back. **This folder** looks through everything inside it, and **Everywhere** looks through your whole PC.

### See it before you open it

[![A PDF shown beside a list of files, with page and zoom buttons](docs/screenshots/preview.webp)](docs/screenshots/preview.webp)

Read PDFs, flip through slides, check a spreadsheet, zoom into a photo or play a video, right beside the list. Press <kbd>Space</kbd> for a large floating view. You don't need Microsoft Office for it. [About previews](docs/usage.md#previews)

### Give every folder its own look

[![A folder of photos in large pictures, divided by the headings Today and Last 7 days](docs/screenshots/thumbnails.webp)](docs/screenshots/thumbnails.webp)

| Downloads as a detailed list | A project as icons |
| --- | --- |
| [![The Downloads folder in the Details view with date, type and size](docs/screenshots/view-details.webp)](docs/screenshots/view-details.webp) | [![A project folder shown as icons](docs/screenshots/view-icons.webp)](docs/screenshots/view-icons.webp) |

Choose a view once and Velocity remembers it for that folder only. Sort by date and the files stand under **Today**, **Last 7 days** and **Last 30 days** in every view. A date bar jumps from month to month, and long folders scroll smoothly. [All views](docs/usage.md#browse-folders-in-the-workspace)

### Drag a tab, split the window

[![Three folders in one window. A fourth tab is being dragged in, with buttons for the sides and a lime tint on the space it will get](docs/screenshots/split-panes.webp)](docs/screenshots/split-panes.webp)

Drop a tab onto the files and it docks where the tint shows, up to four folders at once. Drag it out again, reorder it, or give it a window of its own. [Tabs and panes](docs/usage.md#browse-folders-in-the-workspace)

### Collect files in a drawer

[![The Shelf open below a folder like a drawer, with three photos, three documents and a folder standing in it](docs/screenshots/shelf.webp)](docs/screenshots/shelf.webp)

Start dragging and the **Shelf** rises from the bottom of the window. Drop files in from as many folders as you like, then copy or move them all at once. Folders also open while you hold files over them, so you can drop something several levels deep. [How copying works](docs/file-management.md#copy-move-and-delete)

### Start where you left off

| Dark | Light |
| --- | --- |
| [![The overview in the dark theme, with pinned folders, drives, recent files and tags](docs/screenshots/home.webp)](docs/screenshots/home.webp) | [![The same overview in the light theme](docs/screenshots/home-light.webp)](docs/screenshots/home-light.webp) |

Every new tab opens an overview of your pins, folders, drives and tags. Velocity can follow the theme and accent color of Windows. High contrast, larger text and reduced motion work too, and on Windows 11 you can turn on glass.

### And the rest of the day

<table>
  <tr>
    <td width="50%" valign="top">
      <a href="docs/screenshots/quick-look.webp"><img src="docs/screenshots/quick-look.webp" alt="Quick Look with a sunset photo, buttons to zoom and turn it, and Open"></a><br>
      <strong>One key for a closer look.</strong> <kbd>Space</kbd> opens a file in a floating window. The arrow keys show the next one.
    </td>
    <td width="50%" valign="top">
      <a href="docs/screenshots/archive.webp"><img src="docs/screenshots/archive.webp" alt="The files inside a ZIP archive, listed like a normal folder"></a><br>
      <strong>ZIP, 7z and RAR open like folders.</strong> Look inside, preview a file and take out only what you need. <a href="docs/archive-capabilities.md">Formats and results</a>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <a href="docs/screenshots/phone.webp"><img src="docs/screenshots/phone.webp" alt="The camera folder of an Android phone with six chosen photos"></a><br>
      <strong>Your Android phone over USB.</strong> Browse its folders and copy photos to your PC. <a href="docs/file-management.md#phones">Phones in detail</a>
    </td>
    <td width="50%" valign="top">
      <a href="docs/screenshots/compress.webp"><img src="docs/screenshots/compress.webp" alt="The Compress window with a name, the formats ZIP, 7z and tar.zst, three compression levels, a password and parts"></a><br>
      <strong>Pack it your way.</strong> ZIP, 7z or tar.zst, with a password or in parts if you want.
    </td>
  </tr>
</table>

### Or just dunk it

[![Recycle Shot. A document crumpled into a paper ball is pulled back in front of a bin, and a dotted line shows where it will fly](docs/screenshots/recycle-shot.webp)](docs/screenshots/recycle-shot.webp)

Turn on **Recycle Shot** in Settings, pull the file back and let go. It lands in the Recycle Bin, and <kbd>Ctrl</kbd> + <kbd>Z</kbd> brings it back. A miss deletes nothing. [How to aim](docs/usage.md#recycle-shot)

<sub>The film and the pictures show Velocity's own interface with made-up files.</sub>

## The numbers

<p align="center">
  <img src="docs/media/numbers.webp" width="100%" alt="7 milliseconds to search 1,000,000 files and folders. 0.24 seconds to get 622,515 files ready after a start. 0.4 seconds from the click to an open window. 0.2 seconds to show a 24 megapixel photo. 10 seconds to pack 330 MB as 7z. 0 files uploaded. 0.8 seconds to list the first files on a phone. 61 MB for the whole app, in one file.">
</p>

A blink of an eye takes a few hundred milliseconds. These are real measurements, in plain words:

| What happens | How long it takes | What that means |
| --- | --- | --- |
| Search 1,000,000 files and folders | **7 ms** for one common word, 2 ms for two words | Results keep up with your typing |
| Start Velocity with 622,515 files | **0.24 s** until you can search, 1.2 s the very first time | Ready when you are |
| Open the window | **0.4 s** | It is there when you click |
| Show a PDF with 14 pages | **0.4 s**, then 3 ms when you come back to it | You can flip through files |
| Show a photo with 24 megapixels | **0.2 s**, then 1 ms | The same for large photos |
| List a phone folder with 1,158 files | First files after **0.8 s**, all after 12 s, next time 0.1 s | You can start choosing at once |
| Copy from a phone over USB | **37 MB** every second | About nine photos of 4 MB per second |
| Unpack a ZIP with 5,002 small files | **1.5 s**. Windows `tar` 2.3 s, 7-Zip 3.7 s | Less waiting for downloads |
| Pack 330 MB as 7z | **10 s** for 88 MB. 7-Zip 39 s for 85 MB | Four times as fast, a little larger |

<details>
<summary><strong>How this was measured, and where Velocity is slower</strong></summary>
<br>

All tests ran in December 2026, most of them with versions before 0.12.0, on one Windows 11 PC with an SSD, a 20-thread processor and 16 GB of memory. Your PC will give other numbers. The files were already in the Windows file cache, so the first start after a reboot takes longer. The search times are the middle value of repeated searches in a loaded index, without the short pause after your last key. The phone was a Samsung Galaxy S24+.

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
| **Any folder** | <kbd>Ctrl</kbd> + <kbd>E</kbd> searches the open folder or the whole PC, without choosing folders first |
| **Plain words** | Names, kinds, dates, sizes and places in one sentence, with typing mistakes forgiven |
| **Text inside files** | PDFs, slides, spreadsheets, documents, books, notes and code. Off until you choose a folder |
| **By meaning** | Finds the same thing said in other English words. No graphics card and no download needed |
| **Inside archives** | Shows files such as `photos.zip › beach.jpg` among the results. Off until you choose a folder |
| **Text in screenshots** | Reads pictures with the text recognition built into Windows |
| **Unplugged drives** | Remembers the names on a drive, so you can look them up later |
| **Saved filters** | Name, kind, size and date in one window, kept for the next folder |
| **Saved searches** | Keeps the words, filters and order. “Last week” always means last week |

</details>

<details open>
<summary><strong>Look</strong></summary>

| | |
| --- | --- |
| **Preview** | Photos, PDFs, Word, Excel and PowerPoint files, Markdown, code, archives, music and video |
| **Quick Look** | <kbd>Space</kbd> opens a floating window, and the arrow keys move to the next file |
| **Views** | Pictures and icons in three sizes, List, Details and Columns. Every folder remembers its own |
| **By date** | Headings such as **Today** and **Last 7 days** in every view, and a date bar for photos |
| **Folder icons** | Give a folder a color or a picture of its own |

</details>

<details open>
<summary><strong>Organize</strong></summary>

| | |
| --- | --- |
| **Tabs and panes** | Up to four folders side by side, and they come back at the next start |
| **Overview** | Pins, folders, drives, saved workspaces and tags in every new tab |
| **Safe copies** | Pause, continue, retry and undo. Replaced files go to the Recycle Bin |
| **Undo** | <kbd>Ctrl</kbd> + <kbd>Z</kbd> also brings back deleted files. <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>Z</kbd> shows the whole history |
| **USB drives** | Eject them from the sidebar when nothing uses them |
| **Rename many files** | See all new names first, then undo them together if you change your mind |
| **Tags and favorites** | Mark files from different folders and find them in one place |
| **Shelf** | A drawer that collects files from several folders, then copies or moves them together |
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
| **Paired devices** | [Send files through KDE Connect](docs/usage.md#web-bookmarks-and-paired-devices), if you have it installed |
| **Web bookmarks** | [Keep links in local collections](docs/usage.md#web-bookmarks-and-paired-devices) and move them to another PC |
| **Temporary search** | Search one folder in a separate session that keeps its index in memory |
| **Full Windows menu** | Everything other programs add to a right-click, under **More options** |
| **File Explorer menu** | [Extract and compress](docs/usage.md#use-the-file-explorer-menu) with a right-click in File Explorer, if you turn it on |
| **Your file explorer** | [Folders, drives and <kbd>Windows</kbd> + <kbd>E</kbd> open in Velocity](docs/usage.md#make-velocity-your-file-explorer), if you say yes. One switch puts it back |
| **Files for other apps** | [**Upload**, **Open** and **Save As** in other apps use Velocity](docs/usage.md#choose-files-in-velocity-from-other-apps). Off until you turn it on |
| **Start menu and desktop icon** | Opens Velocity again after you quit it. It adds itself to the Start menu once, and the desktop icon is off until you turn it on |
| **Updates** | Open a newer download and choose **Update**. Your settings and tabs stay |
| **Tour** | Six short pages with examples to try, at the first start or later from Settings |
| **Languages** | English, Spanish and French. Some messages stay in their original language |
| **Start with Windows** | Waits near the clock, so the first search is ready. Off until you turn it on |

</details>

## Shortcuts

| Do this | Press |
| --- | --- |
| Open Velocity from any app | <kbd>Alt</kbd> + <kbd>Space</kbd> |
| Search from an open folder | <kbd>Ctrl</kbd> + <kbd>E</kbd> |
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
| Go to the next pane | <kbd>F6</kbd> |
| Open the overview | <kbd>Alt</kbd> + <kbd>Shift</kbd> + <kbd>Home</kbd> |
| See everything you can undo | <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>Z</kbd> |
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

It runs beside it, and if you say yes, folders and <kbd>Windows</kbd> + <kbd>E</kbd> open in Velocity. One switch in Settings puts File Explorer back. Files you copy in one can be pasted in the other, and you can drag between them.

</details>

<details>
<summary><strong>How do I update it?</strong></summary>
<br>

Download the new version, open it and choose **Update**. It replaces the old file and keeps your settings, tabs and icons. Velocity never downloads an update by itself. [More about updating](docs/download.md#updating)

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
