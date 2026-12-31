# Managing files in Velocity

[Back to using Velocity](usage.md)

Velocity asks before replacing files, permanently deleting items, or emptying the Recycle Bin. Work on the disk runs in the background, so the window stays usable.

## Copy, move and delete

Copies, moves and deletes run two at a time. Further jobs wait their turn. **Transfers** at the bottom of the window lists each job with its progress, speed and time left. You can pause, resume and cancel jobs, and retry the items that failed.

- **Ask before deleting.** This setting is on by default. Turn it off to send selected items to the Recycle Bin immediately. Permanent deletion and emptying the Recycle Bin still require confirmation.
- **Names that are taken.** Review conflicts in Transfers. Keep both, skip the incoming item, or enter a new name. You can apply a choice to the remaining matching conflicts. If a name becomes taken after review, use **Try again** to review that item.
- **Replace file** puts the existing file in the Recycle Bin before publishing the incoming file. **Merge folders** keeps files that exist only in the destination and replaces matching files. Velocity leaves a conflicting file in place on drives without a Recycle Bin.
- **Moves between drives.** The source leaves for the Recycle Bin only after every byte was copied and checked. If one item could not be copied, the source stays.
- **Links.** Symbolic links and junctions are not followed. They are listed as skipped.
- **Undo** covers common file operations, including renames, moves, copies, and replaced files still in the Recycle Bin. Press **Ctrl+Alt+Z** to see the session's undo and redo history. **Ctrl+Z** undoes the latest operation and **Ctrl+Y** redoes it.

Drag files between panes, tabs, folders, places and other apps. Dropping on the same drive moves, and dropping on another drive copies. Hold **Ctrl** to copy or **Shift** to move. A label at the pointer says what will happen.

Rest on a folder during a drag to see what is inside, and go on from folder to folder without letting go. A highlighted row shows where the file will land. Files that are already there are listed too, and dropping on one puts yours beside it. To turn this off, use **Open folders while dragging** in Settings.

The **Shelf** rises from the bottom of the window when you start to drag files. Drop files from several folders there, open the folder where you want them, and choose **Copy here** or **Move here**. The files stay where they are until then. The **Shelf** button below the files opens and closes it, and taking a card off never deletes the file.

Drag a card out of the drawer to put that item somewhere, or drag the front of the drawer to take everything along. The drag moves the items on the same drive, and <kbd>Ctrl</kbd> copies them. What was moved leaves the drawer by itself. <kbd>Ctrl</kbd> + <kbd>Alt</kbd> + <kbd>B</kbd> adds the selected items; with nothing selected it goes to the first card, where the arrow keys walk through the cards, <kbd>Enter</kbd> shows an item in its folder, <kbd>Delete</kbd> takes it off, and <kbd>Esc</kbd> returns to the files. **Move here** leaves out items that are in the folder already.

**New text file** in the menu of a folder makes an empty file and lets you type its name. **Open with…** shows the Windows list of apps for a file. Both also work for search results. **Open with…** is not offered for items inside archives, on phones or in the Recycle Bin.

## Properties

**Create shortcut** puts a shortcut beside each selected item. **Run as administrator** is offered for programs, scripts and shortcuts to them. Windows asks before it starts them.

**More options…** opens the full right-click menu of Windows, with everything that other programs add, such as antivirus, cloud storage or **Send to**. It runs in a process of its own, so a program that fails in there does not stop Velocity. Rename, delete, cut, copy and shortcuts from that menu are done by Velocity, so they can be undone.

**Properties**, or **Alt+Enter**, opens a window for the selected items, or for the folder when nothing is selected. It is not offered for items inside archives, on phones or in the Recycle Bin.

- **Overview** shows the size, the place, the dates, the app that opens the file, and the read-only and hidden switches. For a folder or several items it shows what kinds of files take the space.
- **Details** lists what the file says about itself, such as the size of a picture, the length of a song or the version of an app.
- **Verify** shows the SHA-256, SHA-1, MD5 and CRC-32 of a file. Paste the checksum from a download page and Velocity says whether it is the same. For signed programs it shows who signed them and whether they were changed since.
- **Access** shows the owner and what each person or group may do.

A file from the internet shows where it came from, with **Unblock**. **Windows properties** opens the window of Windows, which you need to change permissions.

## Recycle Bin

**Recycle Bin** in Places shows where each item came from and when it was deleted. **Restore** puts items back in their folder and never replaces a file that has taken the name. **Delete permanently** and **Empty Recycle Bin** ask first. This is the only place where Velocity deletes for good.

## USB drives

Right-click a USB stick or an external drive in the sidebar and choose **Eject**. Velocity closes its folders on that drive in this window, lets go of it and asks Windows to release the whole device. It then says that the drive can be unplugged. If a program still uses the drive, nothing is cut off and Velocity says so. Other drives on the same device leave with it.

## Phones

Connect an Android phone with a cable, unlock it and choose **File transfer** in its USB notification. It appears in the sidebar under **This PC**, also when it is plugged in later, and leaves when it is unplugged. Drives and USB sticks are listed there too. Its folders open in tabs like any other, with sorting, the filter, subfolders, all views, breadcrumbs and thumbnails.

- Select files or folders and choose **Copy to…** above the list or in the right-click menu to copy them to a folder on your PC. **Ctrl+C** and dragging work too, also into File Explorer.
- **Checked copies.** Each file is written to a hidden folder first and only appears under its name when its size is right. It keeps its date. Taken names are asked about, and copies can be paused, canceled and undone.
- **A pulled cable** never leaves half a file. Finished files stay, and **Retry** in Transfers brings the others when the phone is back.
- **Opening** a file makes a temporary read-only copy. To edit a file or look inside an archive, copy it to your PC first.
- **Read only.** Velocity never changes, renames or deletes anything on a phone.

When a phone is locked, only charging or unplugged, the pane says what to do and shows the files as soon as the phone is ready.

Measured over USB with a Samsung Galaxy S24+:

| | |
| --- | --- |
| First 48 files on screen | 0.8 s |
| Whole camera folder, 1,158 files, first time | 12 s |
| The same folder again | 0.1 s |
| 20 thumbnails | 0.9 s |
| Copying photos and videos | 37 MB/s |

A phone sends one file at a time. Thumbnails and previews go between the files of a copy, so they can wait for a large video to finish. iPhones and other phones were not tested.

## Views

**View** offers the sizes File Explorer has, with the same keys. Every folder keeps the view you gave it, so your pictures can stay in **Medium icons** while Downloads stays in **Details**. Sorting, the size of the icons and the columns belong to it. A folder you have not changed yet shows details with the newest files first, and Gallery shows medium icons. Lists sorted by date have headings such as **Today** and **Last 7 days** in every view.

In a local folder, press **Ctrl+F** and open **More filters** to filter by filename, kind, size, or modified date. Pick a ready-made size or date, or write your own, such as `500 KB` or `2026-08-31`. Turn on **Include subfolders** to browse matching items together. Name the filter and choose **Save filter** to use it again in another folder. Under **Remember the current view**, choose **This folder and subfolders** to give all folders inside the same view, or **Forget** to go back to the usual one.

In **Photos**, use the date bar, the arrows or the month menu to jump between groups by modified date. To customize a local folder, right-click it and use **Choose folder icon…**. Icon images are read from their saved local file paths.

Open **Settings → Browsing** to reorder sections. Use **Settings → Appearance → Language** to switch between English, Spanish, and French. Some messages and Windows-provided labels retain their original language.

| View | Keys |
| --- | --- |
| Extra large icons | **Ctrl+Shift+1** |
| Large icons | **Ctrl+Shift+2** |
| Medium icons | **Ctrl+Shift+3** |
| List | **Ctrl+Shift+5** |
| Details | **Ctrl+Shift+6** |
| Columns | |

Photos, videos, PDFs and other documents show a picture of themselves in the icon views. In the two larger ones, the slider in the same menu or **Ctrl** with the mouse wheel sets any size in between. Files that are only online show a picture when Windows already stored one. Velocity does not download them for it.

Apps and shortcuts show their own icon in every view, and shortcuts go by their name without `.lnk`. Velocity does not load an icon that a shortcut keeps on another computer.

In Details, **Folder sizes** fills the Size column for folders. Sizes are added up in the background without following links. A folder that could only be read in part is marked.

A folder shows up to 100,000 items. Velocity scans at most about 500,000 entries when building the listing. The pane footer indicates an incomplete listing.

**This PC** shows how much space is free on each drive, with a bar that turns red when a drive is more than 90% full. Mapped network drives show no space, because asking one that is away can take a long time. Dates follow the short date and time format chosen in Windows. The line under the files shows the size of the selection. Folders in it are not counted until you calculate their size.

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

Velocity opens the tabs of the last session when it starts, with their views, selections and split panes. Tabs from separate windows come back in the main window. Turn this off with **Settings → Browsing → Reopen tabs**. Named workspaces are saved separately.

## Hidden items

**View → Hidden items** or **Ctrl+H** shows or hides the files and folders that Windows marks as hidden. Shown ones look faded. While they are left out, the line under the files says how many there are. Until you use this option, Velocity follows the setting of File Explorer when it starts. Protected system files such as desktop.ini only show when File Explorer shows them.

Copying, moving or deleting a folder always includes its hidden items, and searching still finds them.

## Toolbar and shortcuts

Choose **Settings → Commands → Toolbar** to add, remove and reorder commands. **Restore default** brings back the original toolbar. In a narrow window, commands that do not fit stay available with **Ctrl+K**. Rest the pointer on any button to see what it does and its shortcut.

Choose **Settings → Commands → Keyboard shortcuts** to change the keys of a command, including Copy, Paste, Rename and Delete. A key can belong to one command only. **Restore all default shortcuts** at the end of that list resets every key. These keys cannot be changed: **Ctrl+K**, **Shift+F10**, **Ctrl+Tab**, **Ctrl+Shift+L**, **Ctrl+1** to **Ctrl+9** for tabs, **Alt+1** to **Alt+4** for panes, the **Alt+Shift** keys that arrange panes, and the keys that move the selection. **Alt+D** goes to the address, as in File Explorer, unless you give it to another command.

## Limits and speed

A folder without access, a drive that goes away and a full drive stop only the work that needs them. Velocity reports what failed and keeps the source.

[Measured times with large folders](benchmarks/2026-12-23-file-management.md)
