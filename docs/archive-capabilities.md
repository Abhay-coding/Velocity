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

Highest memory use while creating archives, on the same PC with a mix of text, half-packed data and JPG files. The large set has 100,000 files and 10 GB, the small one 10,000 files and 1 GB.

| Format | Fast | Balanced | Smallest |
| --- | --- | --- | --- |
| ZIP | 109 MB, large set | 108 MB, large set | 39 MB, small set |
| 7z | 179 MB, large set | 259 MB, small set | 205 MB, small set |
| tar.zst | 192 MB, small set | 249 MB, large set | 215 MB, small set |

A run of 7z Balanced on the large set was stopped after four minutes and had reached 285 MB. 7-Zip and the `tar` command of Windows opened the archives made in these tests. 7z is the slowest format to create: Smallest needed 12 minutes for the small set.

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

## Search in ZIP files

The opt-in index checks up to 512 ZIPs and 75,000 filesystem entries per project scan, retains up to 12 MiB of member data in memory, and shows the first 250 matches. It opens ZIP directories to index names and does not index member contents. The archive search footer shows how much member data the scan retained. A single cached fixture named `docs/setup.md` retained 61 bytes of member data, excluding allocator, archive path, and map overhead.

Run the Windows interaction check with `pwsh -NoProfile -File tools/verify-desktop-controls.ps1 -Archives`. The archive tests can be run with `cargo test --locked -p velocity-ui --all-features archives::`.
