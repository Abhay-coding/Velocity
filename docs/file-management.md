# Managing files in Velocity

[Back to using Velocity](usage.md)

Velocity asks before it replaces, deletes for good or empties anything. Work on the disk runs in the background, so the window stays usable.

## Copy, move and delete

Copies, moves and deletes run two at a time. Further jobs wait their turn. **Transfers** at the bottom of the window lists each job with its progress, speed and time left. You can pause, resume and cancel jobs, and retry the items that failed.

- **Names that are taken.** Velocity asks once, before anything changes. You can keep both, skip or replace. A replaced file goes to the Recycle Bin first. Where a drive has no Recycle Bin, Velocity refuses to replace.
- **Folders with the same name.** Replace merges them. Files that exist only in the target stay.
- **Moves between drives.** The source leaves for the Recycle Bin only after every byte was copied and checked. If one item could not be copied, the source stays.
- **Links.** Symbolic links and junctions are not followed. They are listed as skipped.
- **Undo** covers copied files, moved files and folders, renames and new folders. It does not cover copied folders, or deleted items, which you restore from the Recycle Bin.

Drag files between panes, tabs, folders, places and other apps. Dropping on the same drive moves, and dropping on another drive copies. Hold **Ctrl** to copy or **Shift** to move. A label at the pointer says what will happen.

## Recycle Bin

**Recycle Bin** in Places shows where each item came from and when it was deleted. **Restore** puts items back in their folder and never replaces a file that has taken the name. **Delete permanently** and **Empty Recycle Bin** ask first. This is the only place where Velocity deletes for good.

## Views

**View** offers Details, List, Grid, Thumbnails and Columns. In Grid and Thumbnails, change the size with the slider in the same menu, or with **Ctrl** and **+** or **-**. Each pane remembers its own view.

In Details, **Folder sizes** fills the Size column for folders. Sizes are added up in the background without following links. A folder that could only be read in part is marked.

A folder shows up to 100,000 items. The pane footer says so when a listing is incomplete.

## Rename many files

Select several items and press **F2**. The new names appear while you type. The pattern can contain these parts:

| Part | Becomes |
| :--- | :--- |
| `{name}` | The current name without its extension |
| `{n}` | A number. Set the first number, the step and the digits. |
| `{date}` | The modification date |
| `{folder}` | The name of the containing folder |
| `{ext}` | The extension. Without it, the extension stays as it is. |

You can also find and replace text, with regular expressions if you want. Names that are invalid, repeated or already taken are marked, and nothing is renamed until they are resolved. Files may swap names within one batch. One undo brings all old names back.

## Identical files

Press **Ctrl+K** and choose **Find identical files** in a folder. Velocity compares sizes, then checksums of the complete content. You choose which copies to remove, for example every copy except the newest. Each copy is compared byte by byte once more before it goes to the Recycle Bin, and at least one file of each group always stays.

## Tags

Select files or folders and press **Alt+T** to tag them. Tags appear beside the names and in Places. Choose a tag there to list everything that has it, wherever it is.

Tags are stored in `tags.toml` in Velocity's settings. Your files are not changed, and other apps do not see the tags. A tag follows an item that Velocity moves or renames. An item that was moved by another app is shown as **Not found**. Right-click the empty space of a tag's list to remove the tags of missing items. Items on drives that are not connected keep theirs. A new file with the same address as a tagged one gets its tag.

## Favorites

Right-click a folder and choose **Add to favorites**. Right-click a favorite in Places to rename it, move it up or down, or remove it. A new name changes only the favorite, not the folder.

## Tabs from the last session

Velocity opens the tabs of the last session when it starts, with their views, selections and split panes. Tabs from separate windows come back in the main window. Turn this off with **Workspaces → Reopen tabs at the next start**. Named workspaces are saved separately.

## Toolbar and shortcuts

Right-click the toolbar, or choose the dots at its end, to add, remove and reorder commands. **Restore default** brings back the original toolbar. In a narrow window, commands that do not fit stay available with **Ctrl+K**.

Press **Ctrl+K** and choose **Keyboard shortcuts** to change the keys of a command, including Copy, Paste, Rename and Delete. A key can belong to one command only. **Restore all default shortcuts** at the end of that list resets every key. These keys cannot be changed: **Ctrl+K**, **Shift+F10**, **Ctrl+Tab**, **Ctrl+Shift+L**, and the keys that move the selection.

## Limits and speed

A folder without access, a drive that goes away and a full drive stop only the work that needs them. Velocity reports what failed and keeps the source.

[Measured times with large folders](benchmarks/2026-12-23-file-management.md)
