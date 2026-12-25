# Archive capabilities

| Format | Open, preview, test and extract | Passwords | Create |
| --- | --- | --- | --- |
| ZIP, ZIP64, `.zipx` | Stored, Deflate, Deflate64, BZip2, LZMA, PPMd and XZ members | AES and the older ZIP method | Yes, with AES-256. Files can also be added, renamed and deleted. |
| 7z | LZMA, LZMA2, PPMd, BZip2, Deflate and the usual program filters | Yes, including hidden file names | Yes, with AES-256 and hidden names if wanted |
| RAR and RAR5 | Yes | Yes, including hidden file names | No |
| tar, tar.gz, tar.bz2, tar.xz, tar.zst | Yes | The format has none | tar.zst |
| `.gz`, `.bz2`, `.xz`, `.zst` single files | Yes. `notes.txt.gz` unpacks to `notes.txt`. | The format has none | No |
| ISO and CAB | With the Windows archive reader | No | No |

- `.jar`, `.apk`, `.cbz`, `.cbr` and similar files open as the archives they are. A double-click still belongs to the app that is set for them.
- The content decides, not the name. A RAR file called `photos.zip` opens.
- Split sets open from any part: `.7z.001`, `.zip.001`, `.z01` with `.zip`, `.partNN.rar` and `.r00`. When a part is missing, Velocity names it.
- File names from older Chinese, Japanese, Korean and Russian ZIP files are read in their own alphabet.
- Velocity asks for a password once. It stays in memory while the archive is open and is wiped afterwards. It is never saved, written to a log or given to another program. A wrong password is reported as a wrong password.

## Extract whole archives

Right-click one or more archives in the workspace or in the search results and choose **Extract**. **Archive options** holds the other ways: **Extract here**, **Extract to a new folder**, **Extract to…** and **Test archive**. An open archive has **Extract all**, **Extract to…** and **Test** at the top.

- **Extract** puts a single top-level item straight beside the archive. Several items get a folder named after the archive.
- Files are prepared in a hidden folder on the same drive and appear when the archive is finished. Cancel removes that folder.
- When a name is taken, Velocity asks for **Keep both**, **Skip these** or **Replace**. Replaced files go to the Recycle Bin.
- **Undo** takes back what was extracted. It stops if something in the extracted folder has changed since.
- Velocity asks before it unpacks more than 1 GB that is also over 100 times the size of the archive.
- File dates, empty folders and the mark for files from the internet are kept.
- Links, absolute paths, `..`, Windows device names and alternate data streams are refused. The other files are still extracted, and Transfers lists what was left out and why.
- Damaged files are left out and listed. When an archive is cut off, the files before the cut are extracted.
- Disc images that hold their files only as UDF, such as Windows setup discs, are refused with a message. Open those in File Explorer.
- **Test archive** reads everything and compares the checksums without writing a file.

Whole archives have no fixed size limit.

## Create archives

Right-click files or folders and choose **Compress to ZIP** for one click, or **Compress with options…** for these choices:

- **Format:** ZIP, 7z or tar.zst.
- **Compression:** Fast, Balanced or Smallest.
- **Password**, typed twice, with a button to show it. ZIP and 7z use AES-256. 7z can hide the file names too. ZIP cannot, so the names stay readable.
- **Split into parts** of 25 MB, 100 MB, 1 GB, 4 GB or your own size, up to 999 parts.

What happens then:

- The archive grows in a hidden folder and is read again from start to end. It appears only when everything matches.
- An existing file is never replaced. The new archive gets a number instead.
- JPG, MP4 and other files that are packed already are stored as they are in ZIP and 7z.
- Files that cannot be read are left out and listed in Transfers.
- Pause, cancel and undo work as for other transfers.
- **Recycle originals** appears in Transfers after the check has passed. Velocity compares the files once more and moves nothing if one of them has changed.

## Change a ZIP

Open a ZIP and drop files on the list, paste them with <kbd>Ctrl+V</kbd> or choose **Add file…**. They go into the folder that is shown. <kbd>F2</kbd> renames the selected item and <kbd>Delete</kbd> removes it. If a name is taken, choose **Replace** or **Keep both**.

Unchanged files are copied as they are, without packing them again. The new ZIP is checked before it takes the place of the old one. Before the first change, the original goes into a **Velocity ZIP backup** folder beside it. Split ZIP sets and other formats cannot be changed.

### Measured results

Measured on 24 December 2026 on one Windows 11 PC with 20 threads, 16 GB of memory and an SSD, extracting to the same drive. Each number is the middle of five runs, in seconds. Velocity's own extraction code was timed without its window.

| Archive | Velocity | 7-Zip | WinRAR | Windows `tar` |
| --- | --- | --- | --- | --- |
| 5,002 small files, ZIP | 1.51 | 3.67 | | 2.26 |
| 5,002 small files, 7z | 2.19 | 3.56 | | 2.41 |
| 5,002 small files, RAR | 2.12 | 3.61 | 3.63 | 2.61 |
| One large file, ZIP | 1.02 | 1.49 | | 0.78 |
| One large file, 7z | 0.61 | 0.41 | | 0.70 |
| One large file, RAR | 0.57 | 1.37 | 0.68 | 1.80 |

7-Zip used up to 782 MB of memory for the large 7z file, and Velocity 44 MB. 7z archives packed with PPMd are much slower in Velocity: reading one took 16.8 seconds against 2.5 in 7-Zip.

| 20 GB archive | Highest memory use | Longest wait after Cancel |
| --- | --- | --- |
| ZIP | 15 MB | 0.34 s |
| 7z with a 64 MB dictionary | 78 MB | 0.04 s |
| RAR with a 64 MB dictionary | 139 MB | 0.35 s |

Archives packed with a larger dictionary need about that much memory.

### Creating archives

Measured on 25 December 2026 on the same PC with 2,975 files: source code, programs and one packed video, 330 MB in all. The files were in the Windows file cache. The time of Velocity includes reading the finished archive again to check it, which the other programs do not do. Each value comes from one or two runs of an optimized test build, without the window.

| Format | Fast | Balanced | Smallest |
| --- | --- | --- | --- |
| Velocity, ZIP | 0.8 s, 118 MB | 0.9 s, 110 MB | 1.4 s, 109 MB |
| Velocity, 7z | 3.1 s, 94 MB | 10.3 s, 88 MB | 29 to 32 s, 85 MB |
| Velocity, tar.zst | 0.7 s, 105 MB | 1.9 s, 96 MB | 10.3 s, 93 MB |
| 7-Zip, ZIP | | 6.8 s, 107 MB | |
| 7-Zip, 7z (levels 1, 5 and 9) | 3.2 s, 95 MB | 39.4 s, 85 MB | 57.4 s, 80 MB |
| WinRAR, RAR (normal) | | 6.6 s, 93 MB | |

7-Zip makes 7z files up to 6 percent smaller. The 7z file made with Balanced unpacks in 3.0 seconds.

7z packs several blocks at once. It uses up to a quarter of the free memory and at most about 1 GB, however large the archive is: here 294 MB with Fast and 920 MB with Balanced. With little free memory it uses fewer threads and takes longer. tar.zst used up to 640 MB with Smallest and 252 MB with Balanced. ZIP stayed below 110 MB with 100,000 files and 10 GB.

7-Zip, WinRAR and the `tar` command of Windows opened the 7z file made with Balanced.

## Browse an archive like a folder

Double-click an archive. It opens in the same tab, with the usual breadcrumbs, back and up buttons, filter, views and split view.

- The line at the top shows the number of files, the full size, the packed size, the space saved and whether the archive is encrypted.
- **Packed** and **Saved** are extra columns. Click any column to sort.
- Select files or folders and choose **Extract selected** to put them beside the archive, or **Extract to…** for another folder.
- <kbd>Ctrl+C</kbd> copies them, so you can paste them in Velocity, File Explorer or another app. You can also drag them to the other pane, the Desktop or File Explorer. They are unpacked when you release the mouse button, and <kbd>Esc</kbd> stops it.
- <kbd>Space</kbd> previews a file with the same viewers as in folders, up to 2 GB.
- <kbd>Enter</kbd> or a double-click opens a file in its own app. After you save a change to a file from a ZIP, Velocity asks whether to put it back. An edited copy that never went back stays in a `velocity-open-` folder in `%TEMP%`. Files from other formats open as read-only copies.
- An archive inside an archive opens the same way. Files in an inner archive can be read and extracted, and not changed.
- A locked archive asks for its password in the tab. If only the contents are locked, the list is visible first.

One folder shows up to 100,000 items. Links, special entries, absolute paths, traversal segments, Windows device names and alternate data streams are left out, and the line at the top says how many.

On 24 December 2026 a ZIP with 100,000 files in one folder opened in 1.0 to 1.9 seconds in a test build without optimizations. Drawing the list while jumping through it took 96 to 104 ms a frame, against 86 to 100 ms for a ZIP with 60 files in the same build.

### Already extracted?

When a folder beside the archive holds all its files with the same names and sizes, the line at the top says so, and **Open extracted folder** goes there. The contents are not compared. The check stops after 0.2 seconds, so for a very large archive or a slow drive it may say nothing.

## Search inside archives

Files in archives can appear in the main search, marked like `photos.zip › beach.jpg`. This is off until you choose **Search archives** and pick folders.

- It covers ZIP, 7z, RAR, tar, compressed tar, ISO and CAB files. Archives under other names, such as `.jar` and `.cbz`, are left out. An archive that lies in another archive is listed as one file.
- The filters for name, type, size, date and location work on these files.
- Words inside documents are found too when **Text inside files** is on for the same folder. Documents are unpacked to a temporary folder for a moment and deleted at once. This has a time limit, and an archive that would grow enormously is left out.
- Enter opens the file. The preview shows it. The right-click menu extracts it, copies it or shows it in its archive. To rename or delete it, open its archive first.
- No password is used or asked for while names are read. Archives that hide their names are counted as not readable. Opening a locked file leads to its archive, which asks.
- New, changed and deleted archives are noticed while Velocity runs. An archive that takes longer than a minute to list is left out.
- The names are saved in `%LOCALAPPDATA%\Velocity\archives`, without encryption. **Turn off** deletes them and keeps your choice of folders.

The names may use up to 64 MB of memory. Then the list stops growing and the panel says that it is full.

Measured on one PC with 100,000 files and 1,000 ZIP files that hold 500,000 names:

| | Result |
| --- | --- |
| Memory for the names | 26 MB. The most the test program used while it built the list was 98 MB |
| First reading of the 1,000 archives | 30 seconds in the background |
| Next start | 0.2 seconds |
| Saved list | 25 MB on the drive |
| Search with archives off | Same speed and memory as 0.8.1 |
| Search with archives on | 0.6 to 9 ms for the same searches, over six times as many names. Without archives: 0.1 to 5 ms |

The first search after a pause takes longer, up to about 16 ms with archives on and 7 ms without.

**Find in files → Duplicates** also compares the files of a folder with the archives in it. A match has the same size and the same CRC-32 checksum. Formats without checksums, such as tar, are unpacked for a moment to compare them. Locked files are left out.

Run the Windows interaction check with `pwsh -NoProfile -File tools/verify-desktop-controls.ps1 -Archives`. The archive tests can be run with `cargo test --locked -p velocity-ui --all-features archives::`.
