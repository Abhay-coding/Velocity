# Phase 8 file tools

| Step | Available in Velocity | Outstanding checks and scope |
| --- | --- | --- |
| 8.1–8.2 | Browse archives and opt in to ZIP member search by project. | See the archive capability matrix for format-specific limits. |
| 8.3 | Copy and move between panes, copy and paste Windows file lists, pause and cancel transfers, verify copied bytes, skip or keep both on a collision, duplicate, rename, paste text into a new file, and send regular files to the Windows Recycle Bin. Supported file copy, move, rename, and extraction have identity-checked session undo and redo. | Disk-full, interrupted SMB, and cancellation midway through a folder transfer need dedicated fixtures. External drag-and-drop, Cut, image clipboard paste, replacement, bandwidth limits, reversible flattening, and in-app Recycle Bin restore remain unimplemented. |
| 8.4 | Workspace attempts to pass neighboring-file context to the Windows default image handler. Search results spanning folders open the selected image individually. | Photos opened the selected Workspace image but stayed on it when Previous or Next was pressed. Explorer advanced to the adjacent image with the same fixtures. The Workspace handoff remains open. |
| 8.5 | Preview styled source lines, Markdown, CSV and TSV, and bounded hex. PDF first pages and Office OpenXML excerpts run in a killable child process with a deadline. | Rich audio and video, message and font preview, full Office layouts, and timing measurements for each new format. |
| 8.6 | Create and verify ZIP, 7z, and tar.zst. Add files to a staged ZIP, verifying members and password protection before replacement and keeping a backup. | In-place authoring of existing 7z and tar archives and additional encrypted archive variants. |
| 8.7 | Save file and archive references to the Shelf, tag them with colors, and surface unavailable references. Review a batch rename or a rule based on name, extension, kind, size, or age before applying it. Completed moves and renames use the file operation history. Folder bookmarks use the existing Places pins. | Batch rename cycles, named persistent organizer rules, and cross-root participant acceptance. |
| 8.8 | Inspect properties, SHA-256, Git status, and allocated disk usage. The drill-down shows partial results for skipped or unreadable items and counts hard links once per scan. | Validate against a genuine cloud placeholder fixture. |
| 8.9 | The opt-in Downloads inbox monitors finished arrivals and lets users schedule, snooze, dismiss, or keep an item. The tray menu displays outstanding reminders. | Desktop notifications, an automatic expiry pilot, and verified Recycle Bin restore receipts. The inbox tracks reminders and does not move or remove downloads. |

## Using file operations

Open a folder in Workspace and choose **File operations**. The active pane supplies files and the other pane supplies the destination for **Copy across** and **Move across**. **Copy files** and **Paste files** use the Windows clipboard. **Verify copies** checks the primary data stream before publication. Windows CopyFileEx preserves supported alternate data streams.

File undo and redo apply to receipts created during the current session. Velocity checks each file identity and its modification metadata before changing it. Copy undo parks a file beside its destination until redo is discarded or Velocity closes. Folder transfers and Recycle Bin operations can be recovered through the workspace or Windows Recycle Bin as applicable. A failed cross-volume move after publication leaves a verified destination copy and reports that path.

When browsing an archive opened from a split workspace, **Extract to workspace** shows the destination path and checks the directory identity again before publishing the file. Extraction appears in Workspace undo history. A ZIP edit preserves the original in a sibling backup folder. Review the reported backup path before removing it.

Press **Ctrl+K** to find **Open Shelf**, **Add to Shelf**, or **Downloads reminders**. The Downloads pilot watches only the Windows Downloads folder after opt-in, checks file identities across scans, and excludes common browser temporary suffixes. **Unsure** schedules four days. A custom date is interpreted as 9 AM local time. Pending and due items stay in the inbox and are never eligible for automatic file removal in this pilot.

## Local verification

Run `cargo test --locked --workspace --all-features` and `pwsh -NoProfile -File tools/verify-desktop-controls.ps1`. The Windows suite exercises cross-pane copy, undo and redo, archive extraction into the other pane and undo, isolated PDF first-page rendering, and the existing workspace restore. Run `pwsh -NoProfile -File tools/verify-desktop-controls.ps1 -Archives` for the dedicated archive browser and member index checks.

### Windows verification on December 11, 2026

| Check | Observed result |
| --- | --- |
| Archive browsing and project search | The desktop fixture passed breadcrumbs, empty folders, filtering, Space preview, labeled member search, refresh after archive changes, and opting out. |
| Locked destination | With the existing target held under an exclusive Windows file handle, **Skip** preserved it and **Keep both** copied the source to the next available name. The source and original target retained their bytes. |
| Move between fixed volumes | Moved a 1,703,936-byte fixture from NTFS `C:` to NTFS `D:`. The destination matched byte for byte, and the original appeared in the Windows Recycle Bin at its original location. This operation has no in-app undo receipt. |
| Disk usage | A 2,400-file repository-shaped fixture with 24 hard links and one junction took 831 ms in a debug build. It counted 19,660,800 allocated bytes, skipped the junction, marked the result partial, and honored cancellation before reading allocation data. |
| Microsoft Photos 2608.1401.21.0 | Workspace and mixed-folder search both opened the selected image. The mixed-folder search opened it individually as designed. Previous and Next stayed on the same image after the Workspace handoff. Explorer's Previous moved from the middle fixture to the preceding file in name order. |
| Document worker | The desktop fixture rendered a PDF first page. Three minimal OpenXML fixtures returned their expected text or cell value. One debug-process sample took 1,631 ms for DOCX, 124 ms for PPTX, and 122 ms for XLSX, including process startup. |
| Desktop regression | The standard suite passed on retry, including tab and pane restoration. An earlier run stopped during Page Up selection. The earlier 200% preview timeout was resolved on 12 December by sizing test windows at the renderer scale. The [full accessibility run passed](phase-10-windows.md#regression-evidence). |

Repeat the cross-volume and disk usage checks from an unelevated Windows account. Choose a writable directory on a second fixed volume for the move. The test creates a unique source in the system temporary directory and sends it to the Recycle Bin, where it can be inspected.

```powershell
$env:VELOCITY_SECOND_VOLUME_FIXTURE = 'D:\path\to\test-directory'
cargo test --locked -p velocity-ui cross_volume_move_verifies_before_recycling -- --ignored --nocapture
cargo test --locked -p velocity-ui measures_repository_scan_with_hard_links_and_a_junction -- --ignored --nocapture
```

The full Explorer and RustyFiles comparison, a timed end-to-end journey under concurrent copy and indexing, and the participant runs still need their own validation. The Downloads inbox is a reminder-only pilot. Tests for automatic expiry, desktop notifications, and their recovery flows depend on those features being implemented.
