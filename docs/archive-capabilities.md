# Archive capabilities

| Format | Browse folders and filter members | Passwords | Space preview and extract one file | Edit archive |
| --- | --- | --- | --- | --- |
| ZIP | Yes, with direct access to the central directory. Exact duplicate names use the Windows reader when available. | WinZip AES and legacy ZIP passwords for member data | Text and supported images. Stored and Deflate members use the ZIP reader. Duplicate-name members use their directory entry order. | Create and add files with validation and a backup |
| 7z | With the Windows archive reader | Depends on the Windows reader. Encrypted headers can prevent listing. | Text and supported images from readable files | Create |
| RAR and RAR5 | With the Windows archive reader. Consecutive `partNN.rar` and `.rar` plus `.rNN` volumes are opened in order. | Depends on the Windows reader. Encrypted headers can prevent listing. | Text and supported images from readable files | Read-only |
| tar, tar.gz, tar.bz2, tar.xz and tar.zst | With the Windows archive reader and its compression filters | No password support | Text and supported images from readable files | Create tar.zst |
| ISO | With the Windows archive reader | No password support | Text and supported images from readable files | Read-only |

Velocity loads member names when you open an archive or search an opted-in project. The Windows reader is optional and availability varies by Windows build and archive codec. If it is unavailable, ZIP browsing and project ZIP member search still work. Nested archives appear as files. Preview and extraction skip links, special entries, absolute paths, traversal segments, Windows device names, and alternate data streams. Extraction rejects linked or unavailable destination folders, stages a single file in the chosen folder, and publishes it only after validation. The selected member's basename is used as the output filename.

Browsing limits input to 512 MiB, the directory to 50,000 entries, and paths to 32 levels. The Windows reader additionally limits declared expanded data while it scans the directory. Preview reads up to 4 MiB with a three-second worker deadline. Extraction reads up to 128 MiB with a 30-second worker deadline. The workers check cancellation and deadlines between reads and before publishing a file. Disk or codec calls already in progress can take longer to return.

The opt-in index checks up to 512 ZIPs and 75,000 filesystem entries per project scan, retains up to 12 MiB of member data in memory, and shows the first 250 matches. It opens ZIP directories to index names and does not index member contents. The archive search footer shows how much member data the scan retained. A single cached fixture named `docs/setup.md` retained 61 bytes of member data, excluding allocator, archive path, and map overhead.

Run the Windows interaction check with `pwsh -NoProfile -File tools/verify-desktop-controls.ps1 -Archives`. The archive tests can be run with `cargo test --locked -p velocity-ui --all-features archives::`.
