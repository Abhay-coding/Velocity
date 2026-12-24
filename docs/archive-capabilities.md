# Archive capabilities

| Format | Browse folders and filter members | Passwords | Space preview and extract one file | Edit archive |
| --- | --- | --- | --- | --- |
| ZIP | Yes, with direct access to the central directory. Exact duplicate names use the Windows reader when available. | WinZip AES and legacy ZIP passwords for member data | Text and supported images. Stored and Deflate members use the ZIP reader. Duplicate-name members use their directory entry order. | Create and add files with validation and a backup |
| 7z | With the Windows archive reader | Depends on the Windows reader. Encrypted headers can prevent listing. | Text and supported images from readable files | Create |
| RAR and RAR5 | With the Windows archive reader. Consecutive `partNN.rar` and `.rar` plus `.rNN` volumes are opened in order. | Depends on the Windows reader. Encrypted headers can prevent listing. | Text and supported images from readable files | Read-only |
| tar, tar.gz, tar.bz2, tar.xz and tar.zst | With the Windows archive reader and its compression filters | No password support | Text and supported images from readable files | Create tar.zst |
| ISO | With the Windows archive reader | No password support | Text and supported images from readable files | Read-only |

## Extract whole archives

Right-click one or more archives in the workspace or in the search results and choose **Extract**. **Archive options** holds the other ways: **Extract here**, **Extract to a new folder**, **Extract to…** and **Test archive**. The archive window has **Extract all** and **Test**.

| Format | Extract everything and test | Reader |
| --- | --- | --- |
| ZIP, including ZIP64 | Stored, Deflate, Deflate64, BZip2, LZMA, PPMd and XZ members | `zip` |
| 7z | LZMA, LZMA2, PPMd, BZip2, Deflate, and the usual program filters | `sevenz-rust2` |
| RAR and RAR5, including split sets | Yes. Any part of the set can be chosen. | `rars` |
| tar, tar.gz, tar.bz2, tar.xz, tar.zst and ISO | With the Windows archive reader | Windows |

- **Extract** puts a single top-level item straight beside the archive. Several items get a folder named after the archive.
- Files are prepared in a hidden folder on the same drive and appear when the archive is finished. Cancel removes that folder.
- When a name is taken, Velocity asks for **Keep both**, **Skip these** or **Replace**. Replaced files go to the Recycle Bin.
- **Undo** takes back what was extracted. It stops if something in the extracted folder has changed since.
- Velocity asks before it unpacks more than 1 GB that is also over 100 times the size of the archive.
- File dates, empty folders and the mark for files from the internet are kept.
- Links, absolute paths, `..`, Windows device names and alternate data streams are refused. The other files are still extracted, and Transfers lists what was left out and why.
- Damaged files are left out and listed. When an archive is cut off, the files before the cut are extracted.
- Files that need a password are left out with **Needs a password**. Archives with hidden file names cannot be opened. Split `.7z.001` and `.zip.001` sets are not supported.
- Disc images that hold their files only as UDF, such as Windows setup discs, are refused with a message. Open those in File Explorer.
- **Test archive** reads everything and compares the checksums without writing a file.

The size limits below are for browsing, previews and **Extract file**. Whole archives have no fixed size limit.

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

## Browse and preview

Velocity loads member names when you open an archive or search an opted-in project. The Windows reader is optional and availability varies by Windows build and archive codec. If it is unavailable, ZIP browsing and project ZIP member search still work. Nested archives appear as files. Preview and extraction skip links, special entries, absolute paths, traversal segments, Windows device names, and alternate data streams. Extraction rejects linked or unavailable destination folders, stages a single file in the chosen folder, and publishes it only after validation. The selected member's basename is used as the output filename.

Browsing limits input to 512 MiB, the directory to 50,000 entries, and paths to 32 levels. The Windows reader additionally limits declared expanded data while it scans the directory. Preview reads up to 4 MiB with a three-second worker deadline. Extraction reads up to 128 MiB with a 30-second worker deadline. The workers check cancellation and deadlines between reads and before publishing a file. Disk or codec calls already in progress can take longer to return.

The opt-in index checks up to 512 ZIPs and 75,000 filesystem entries per project scan, retains up to 12 MiB of member data in memory, and shows the first 250 matches. It opens ZIP directories to index names and does not index member contents. The archive search footer shows how much member data the scan retained. A single cached fixture named `docs/setup.md` retained 61 bytes of member data, excluding allocator, archive path, and map overhead.

Run the Windows interaction check with `pwsh -NoProfile -File tools/verify-desktop-controls.ps1 -Archives`. The archive tests can be run with `cargo test --locked -p velocity-ui --all-features archives::`.
