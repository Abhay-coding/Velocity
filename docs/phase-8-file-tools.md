# Phase 8 file tools

| Step | Available in Velocity | Acceptance still open |
| --- | --- | --- |
| 8.1–8.2 | Browse archives and opt in to ZIP member search by project. | See the archive capability matrix for format-specific limits. |
| 8.3 | Copy and move between panes, copy and paste Windows file lists, pause and cancel transfers, verify copied bytes, skip or keep both on a collision, duplicate, rename, paste text into a new file, and send regular files to the Windows Recycle Bin. File copy, move, rename, and extraction have identity-checked session undo and redo. | Explorer, browser, and Outlook drag-and-drop, Cut, image clipboard paste, replace-on-conflict, bandwidth limits, folder flattening and undo, and in-app Recycle Bin restore. Cross-volume file moves verify a copy before recycling the source. Test this path on two real fixed volumes. Disk-full, locked destination, and SMB failure scenarios need an isolated Windows fixture. |
| 8.4 | When opening an image from a folder, pass a neighboring-file query to the Windows default handler. Search results spanning folders use the existing individual-file open. | Verify Previous and Next in the installed Photos app and compare its ordering to Explorer. |
| 8.5 | Preview styled source lines, Markdown, CSV and TSV, and bounded hex. PDF first pages and Office OpenXML excerpts run in a killable child process with a deadline. | Rich audio and video, message and font preview, full Office layouts, and timing measurements for each new format. |
| 8.6 | Create and verify ZIP, 7z, and tar.zst. Add files to a staged ZIP, verifying members and password protection before replacement and keeping a backup. | In-place authoring of existing 7z and tar archives and additional encrypted archive variants. |
| 8.7 | Save file and archive references to the Shelf, tag them with colors, and surface unavailable references. Review a batch rename or a rule based on name, extension, kind, size, or age before applying it. Completed moves and renames use the file operation history. Folder bookmarks use the existing Places pins. | Batch rename cycles, named persistent organizer rules, and cross-root participant acceptance. |
| 8.8 | Inspect properties, SHA-256, Git status, and allocated disk usage. The drill-down shows partial results for skipped or unreadable items and counts hard links once per scan. | Benchmark a large repository with junctions, hard links, and cloud placeholders. |
| 8.9 | The opt-in Downloads inbox monitors finished arrivals and lets users schedule, snooze, dismiss, or keep an item. The tray menu displays outstanding reminders. | Desktop notifications, an automatic expiry pilot, and verified Recycle Bin restore receipts. The inbox tracks reminders and does not move or remove downloads. |

## Using file operations

Open a folder in Workspace and choose **File operations**. The active pane supplies files and the other pane supplies the destination for **Copy across** and **Move across**. **Copy files** and **Paste files** use the Windows clipboard. **Verify copies** checks the primary data stream before publication. Windows CopyFileEx preserves supported alternate data streams.

File undo and redo apply to receipts created during the current session. Velocity checks each file identity and its modification metadata before changing it. Copy undo parks a file beside its destination until redo is discarded or Velocity closes. Folder transfers and Recycle Bin operations can be recovered through the workspace or Windows Recycle Bin as applicable. A failed cross-volume move after publication leaves a verified destination copy and reports that path.

When browsing an archive opened from a split workspace, **Extract to workspace** shows the destination path and checks the directory identity again before publishing the file. Extraction appears in Workspace undo history. A ZIP edit preserves the original in a sibling backup folder. Review the reported backup path before removing it.

Press **Ctrl+K** to find **Open Shelf**, **Add to Shelf**, or **Downloads reminders**. The Downloads pilot watches only the Windows Downloads folder after opt-in, checks file identities across scans, and excludes common browser temporary suffixes. **Unsure** schedules four days. A custom date is interpreted as 9 AM local time. Pending and due items stay in the inbox and are never eligible for automatic file removal in this pilot.

## Local verification

Run `cargo test --locked --workspace --all-features` and `pwsh -NoProfile -File tools/verify-desktop-controls.ps1`. The Windows suite exercises cross-pane copy, undo and redo, archive extraction into the other pane and undo, isolated PDF first-page rendering, and the existing workspace restore. Run `pwsh -NoProfile -File tools/verify-desktop-controls.ps1 -Archives` for the dedicated archive browser and member index checks.

The roadmap performance and Explorer-replacement gates remain open. A separate comparison needs the same fixtures in Explorer, RustyFiles, and Velocity, and should include disk-full, cross-volume, locked and SMB scenarios, timing traces, and keyboard and Narrator acceptance.
