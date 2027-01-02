# Using Velocity

[Back to Velocity](../README.md) · [Build and package for Windows](download.md)

## Search from Windows and scripts

Start Velocity with native search and wait for a folder to become ready. From the folder containing the same executable, run these commands in PowerShell.

```powershell
$page = .\velocity-ui.exe search --json "report" | ConvertFrom-Json
$page.results | Select-Object name, path
.\velocity-ui.exe search --json "ext:pdf" --in "$env:USERPROFILE\Downloads"
.\velocity-ui.exe --search-folder "$env:USERPROFILE\Downloads"
```

The JSON command accepts a filename or native query with at least two characters. It returns the first page in desktop order, the total count when available, and a partial flag. An unavailable desktop or index produces a nonzero exit code. Folder search opens the desktop if needed and narrows the existing index. Add an unindexed folder through **Manage folders** first. Press **Ctrl+Shift+L** to clear the scope.

To add **Search this folder with Velocity** to the current user's Explorer menu, run the following from the repository with the path to your copy. Windows 11 may put the action under **Show more options**. The optional taskbar Jump List adds **Search Downloads** and **Search home folder**.

```powershell
$exe = (Resolve-Path .\target\release\velocity-ui.exe).Path
.\tools\explorer-search.ps1 -Executable $exe
& $exe --jump-list enable
```

Remove the actions before moving or uninstalling that copy.

```powershell
.\tools\explorer-search.ps1 -Executable $exe -Remove
& $exe --jump-list disable
```

In Workspace, enter a drive such as `D:`, a path beginning with `%USERPROFILE%`, or a place such as `shell:Downloads` or `shell:This PC`. Press **Ctrl+K** in a folder to launch Windows Terminal or PowerShell there. Select a file to open it in Notepad. Terminal requires its Windows app execution alias.

## Settings

Press **Ctrl+,** or choose **Settings** at the bottom of the sidebar or in the tray menu.

- **Appearance** has the theme (like Windows, light or dark), glass, the accent color, the text size and animations. **Glass** makes panels see-through with a soft blur of what is behind the window. It needs Windows 11 22H2 or newer and a graphics card that can draw it.
- **Browsing** has the touchpad swipe, reopening tabs, hidden items and the question before deleting.
- **Search** has the shortcut that opens search, the search folders, gentle indexing and remembered searches.
- **Commands** has the toolbar and the keys of every command.
- **Windows** makes Velocity your file explorer, puts its icon in the Start menu or on the desktop, starts it with Windows, sets up the File Explorer menu, and opens [Clean up](#clean-up-this-pc) and the [tour](#take-the-tour).

**Start menu** and **Desktop icon** open Velocity again after you quit it. The first time you start Velocity from a folder of its own, it adds itself to the Start menu. Remove that icon and it stays away until you turn it on here. The desktop icon is off until you turn it on. If you move Velocity, start it once from its new place and the icons follow. An icon of another app with the same name is left alone.

**Start with Windows** opens Velocity near the clock after you sign in, without a window, so the first search is ready. It is off until you turn it on. Windows lists it under **Startup apps**, and a choice made there counts too.

These choices are stored in `appearance.toml` beside the executable. Starting Velocity while it already runs shows the window that is open.

## Take the tour

The first time Velocity starts without a folder or an archive to open, its window fills the screen and a short tour shows what it can do: finding files, looking into them, cleaning up, archives, two folders side by side, and more. Each of its six pages has an example to try. The files in it are only examples, so nothing on your PC changes. **Skip** or <kbd>Esc</kbd> ends it at any time. The left and right arrow keys turn the pages, except while you type on the first one.

Open it again with **Settings → Windows → Tour**, or press <kbd>Ctrl</kbd> + <kbd>K</kbd> and choose **Show the tour**. If you used Velocity before the tour existed, Home shows **See what Velocity can do** beside its heading until you open the tour or hide it. A very small window leaves it out.

## Make Velocity your file explorer

After the tour on the first start, Velocity asks whether folders should open here. **Yes, use Velocity** opens folders and drives from the desktop and from other apps in Velocity, and <kbd>Windows</kbd> + <kbd>E</kbd> too. **Not now** changes nothing, and the question does not come back. It also comes when you skip the tour. Dragging the folder in the picture is only a preview.

Change it at any time with **Settings → Windows → Open folders in Velocity**. While enabled, Velocity also handles its own file and folder prompts, including choosing archive destinations, adding files to ZIP archives, importing bookmarks, and choosing a folder to search. Its picker has Home, Downloads, This PC, a path field, and a filename filter. Turning the setting off restores the previous folder registration and uses the Windows picker for Velocity's prompts.

### Show in folder and mapped drives

With **Open folders in Velocity** on, right-click a file in Windows and choose **Show in folder with Velocity**. On Windows 11, look under **Show more options**. Velocity selects the item without opening it. Turning the setting off removes this command.

For apps that let you specify a file manager, choose the registered Velocity executable. Pass the path as one quoted argument. Replace the examples below with the app's file or folder placeholder.

| Action | Arguments |
| --- | --- |
| Select a file in its folder | `--reveal "Z:\Team files\Report.pdf"` |
| Open a mapped drive | `--browse Z:` |
| Open a shared folder | `--browse "\\server\share\Team files"` |

The drive must already be mapped in your Windows session. Velocity keeps the drive letter and does not create mappings or save credentials. Revealing a drive or share root opens it. With the setting off, these commands go to File Explorer. Apps that call Explorer directly keep using it.

### Choose files in Velocity from other apps

Turn on **Settings → Windows → Choose files in Velocity**. From then on, **Add file**, **Upload**, **Open**, **Save As** and **Choose folder** in another app open Velocity instead of the Windows dialog. It is off until you turn it on, and it works without **Open folders in Velocity**.

A bar at the bottom shows the name and icon of the app that is asking:

- **A file.** Double-click it, or select it and press **Open**. If the app takes several files, select them all first.
- **A place to save.** Open the folder, change the name if you like, and press **Save**. The app still asks before it replaces a file.
- **A folder.** Open it or select it, and press **Choose folder**.

**Cancel**, <kbd>Esc</kbd> or closing Velocity tells the app that you chose nothing. Velocity starts in the folder you last used for that app. A new app starts in the folder you chose from last, or in Downloads after a restart.

Velocity has to run, in the window or in the tray, so turn on **Start with Windows** too. The app still decides which files it takes. If it refuses one or has a question, its own window comes back. It also comes back if Velocity stops or hangs. Programs that run as administrator and apps with a file window of their own keep theirs, and very old file windows stay as they are. Files inside an archive or on a phone have to be copied to the PC first.

### Upload files from Velocity

Drag local files from Velocity onto an upload area that accepts files. For a site or app with an **Upload** button, select the files in Velocity and run **Copy for upload or Open dialog** from <kbd>Ctrl</kbd> + <kbd>K</kbd>, or choose **Copy for upload** from the file menu. Open the app's dialog, paste into its **File name** field, and confirm. For multiple files, select them from one folder and use a dialog that accepts multiple files.

The folder registration applies to your Windows account. Windows continues to provide the desktop, taskbar, and shell services. A folder that is already open in Velocity comes to the front instead of opening twice.

<kbd>Windows</kbd> + <kbd>E</kbd> opens Home, ready for a search, also when Velocity is already in front. To go on in the folder you had open last instead, turn on **Settings → Windows → Windows+E opens the last folder**. The key is answered by the running Velocity, in the window or in the tray, because newer Windows 11 builds can open File Explorer whatever is set. Turn on **Start with Windows** in Settings to have it always. While a program that runs as administrator is in front, Windows keeps the keys to itself and File Explorer opens. Velocity looks only for this key and saves nothing about what you type.

> **Before you delete Velocity's folder**, turn **Open folders in Velocity** off. Otherwise Windows looks for a program that is gone when you open a folder. If you moved Velocity, start it once from its new place.

## Clean up this PC

Choose **Settings → Windows → Clean up**, or press <kbd>Ctrl</kbd> + <kbd>K</kbd> in a folder and type `clean`. Velocity looks for temporary files and for caches that apps build again: Windows, browsers, apps such as Spotify and Steam, and developer tools such as npm and Cargo.

1. The window opens with a preview. It shows how much each place holds. Nothing is deleted yet.
2. Open a line to see where the files are and which are the biggest. Untick what should stay.
3. Choose **Clean**, then **Clean now**.

The files are deleted for good and do not go to the Recycle Bin. Velocity leaves alone files in use, temporary files from the last day, files that changed since the preview, and apps that are running. It does not touch passwords, cookies, history, bookmarks or your own files. The Recycle Bin, thumbnails, crash files and a few slow caches are only cleaned when you tick them. A few places of Windows need Velocity to run as administrator, and the list says which.

Your ticks and the totals of earlier cleanings are stored in `cleanup.toml` beside the executable.

## Search examples

Start with part of a name, then narrow the result set with phrases, extensions, paths, or the **Files** and **Folders** buttons.

| Try typing | Matches |
| :--- | :--- |
| `budget` | Names containing “budget”, regardless of case |
| `budget draft` | Names containing both words in any order |
| `"budget draft"` | Names containing the exact phrase |
| `"C:\Work\Budget Draft"` | Full paths containing the quoted path |
| `ext:pdf;docx budget` | PDF or DOCX files whose names contain “budget” |
| `file: budget` | Matching files only |
| `folder: budget` | Matching folders only |
| `ext:pdf in:"Client Work" exclude:draft` | PDFs in folders named **Client Work**, with draft names excluded |

If no name matches, a query with typing mistakes, such as `quaterly budg ext:pdf`, shows up to five close names with the matching letters highlighted. Filters still apply. Use the arrow keys to select one before pressing Enter.

Choose **Search here** on a result to limit the current search to that folder. Press **Ctrl+Shift+L** to widen the search again. Toggle **Saved searches** to open or close the sidebar. In a wide window, drag its left edge to resize it. Choose **Save search** to keep the current search text, filters, and folder, or click a saved name to run it. Velocity keeps up to 20 searches in `saved-searches.toml` beside the executable.

Open **Filters** to narrow results by type, size, file format, folder, excluded filename text, modification date or text inside files. Under **Modified**, choose **Calendar**, select one day or two dates for a range, and apply the selection. Every active filter is a chip under the search box. Click it to remove the filter.

Or describe what you want, such as `PDFs in Downloads from last week` or `videos larger than 200 MB`. The order and location buttons beside **Filters** change how results are sorted and where Velocity looks. [Requests, filters, suggestions, recent searches and searching inside files](intelligent-search.md)

Choose **Pin folder** from a result to add its folder to the blank search screen. **Enable recents** adds files opened from Velocity. Turn recents off or clear them at any time. Pins and recent files are stored locally in `history.toml` beside the executable, and unavailable paths are hidden.

Choose **Enable launcher** on the blank search screen, then use `>` before an app, Windows Settings page, or bookmark name. The launcher reads Start menu shortcuts and local Edge and Chrome bookmarks. With recents enabled, it learns from the items you open and the searches that led to them. **Reset ranking** clears those preferences.

> [!TIP]
> When several files share a name, the location column shows the shortest paths that distinguish the visible results. Press <kbd>Ctrl</kbd> + <kbd>L</kbd>, then <kbd>Ctrl</kbd> + <kbd>C</kbd>, to copy the selected item’s full path.

Press ↑ or ↓ from the search box to focus the results, then press <kbd>Space</kbd> to preview the selected item. Use ↑ and ↓ in the preview to compare results, <kbd>Enter</kbd> to open the current item, or <kbd>Esc</kbd> to return to the selected row. Velocity previews local text, PNG, JPEG, BMP, and WebP files, lists the first 32 entries in ZIP archives up to 8 MiB, and shows the first frame of Motion JPEG AVI videos up to 24 MiB. Other items show available details. Apps and shortcuts in the results show their own icon. In the wide layout, choose **Show preview here** to preview beside the results.

<details>
<summary><strong>More shortcuts and the compact layout</strong></summary>

- <kbd>Page Up</kbd> and <kbd>Page Down</kbd> move a screen at a time. At the last loaded row, <kbd>Page Down</kbd> fetches more results if available. The default page size is 100.
- <kbd>Esc</kbd> returns from the full-path field to search or hides the window in the tray.
- **All** clears the file or folder filter. If a refresh removes the selected result, select a new one before opening it.
- The wide layout shows item details. Choose **Load metadata** for size and modification time. Switch between light and dark appearance in Settings. Velocity follows Windows contrast themes, animation preferences, and text size.

</details>

## Browse archives and search their members

Right-click an archive and choose **Extract** to unpack all of it. One item goes straight beside the archive, and several get their own folder. **Archive options** can extract into this folder, a new folder or a folder you choose, and can test an archive without writing files. **Transfers** shows the progress, pauses, cancels and asks when a name is taken. Undo takes the files back.

Double-click an archive to open it like a folder, in the same tab. Select files to extract, copy or drag them out, and press <kbd>Space</kbd> to preview one. When you edit a file from a ZIP and save it, Velocity asks whether to put it back into the archive. [More about archives](archive-capabilities.md#browse-an-archive-like-a-folder)

Choose **Search archives** (**Archives** in a narrow window) and pick a folder to find files inside its archives with the main search. They appear as `photos.zip › beach.jpg`, and you can open, preview, extract or copy them from the list. **Turn off** deletes the saved names. [What it covers](archive-capabilities.md#search-inside-archives)

[Archive format capabilities and limits](archive-capabilities.md)

### Use the File Explorer menu

Press **Ctrl+K**, choose **File Explorer menu** and select **Turn on**. The same button is under **Manage folders**. Then right-click files or folders in File Explorer and choose **Velocity**. On Windows 11 the entry is under **Show more options**, or directly with **Shift** and a right-click.

- Archives offer **Smart extract**, **Extract to folder** and **Open in Velocity**. Everything offers **Compress to ZIP** and **Compress…**, which asks for the format, a password and parts.
- A small window shows the progress and asks for a password when an archive needs one. Several selected files, and clicks that follow, share that window. It closes by itself when everything went well. Velocity does not have to be running.
- Velocity also appears in **Open with** for archives. It never becomes the default app by itself.
- The menu is only for your Windows account and needs no administrator rights. **Turn off** removes it completely. Turn it off before you delete a portable copy.
- After you move `velocity-ui.exe`, start it once and the menu follows. When several copies exist, the menu belongs to the one that turned it on.

The same commands work from a script. `--archive` takes `extract`, `extract-to-folder`, `zip` or `compress`, followed by the files.

```powershell
.\velocity-ui.exe --explorer-menu enable
.\velocity-ui.exe --archive extract "$env:USERPROFILE\Downloads\photos.zip"
.\velocity-ui.exe --explorer-menu disable
```

### Convert and compress

Right-click files or folders and choose **Compress to ZIP** to get a ZIP beside them. **Compress with options…** adds 7z and tar.zst, three levels of compression, a password and splitting into parts. **Transfers** shows the progress, and Undo takes the archive away again. [What Velocity can create](archive-capabilities.md#create-archives)

To add files to a ZIP, open it and drop them on the list. **F2** renames and **Delete** removes the selected item. Velocity keeps a backup of the original beside it.

To convert a file, right-click it or press **Shift+F10**, then choose **Convert & compress**. Velocity creates a separate file in the source folder. Existing names get a numbered suffix. The status bar reports the result and elapsed time. Use **Cancel** on the status bar or in File operations to stop a job before publication.

| Selection | Available copies |
| --- | --- |
| JPEG, PNG, BMP or WebP | JPEG, PNG, lossless WebP or a single-image PDF. The menu omits the current format. |
| Photo | **Smaller JPEG** uses quality 76 and saves only if the result is smaller. JPEG and PDF flatten transparency onto white. |
| Local PDF | First page as PNG |
| UTF-8 TXT, Markdown, CSV or log | Editable Word DOCX with plain text paragraphs. Markdown syntax and CSV delimiters stay as text. |

Conversions run locally, one job at a time. Images are limited to 40 megapixels and 128 MiB of input. Image exports are static. A JPEG embedded directly in a PDF retains its metadata, including any GPS tags. Other image exports may omit metadata. Text inputs are limited to 2 MiB. Keep originals for animation, formatting and metadata.

### Previews

Press **Alt+P** in a folder to show or hide the preview pane. Drag its left edge to resize it; Velocity remembers the width. Resizing keeps the page and zoom. The pane follows the selection.

Press **Space** on a selected file to open **Quick Look**, a floating window that also remembers its size. The arrow keys still move through the list behind it. **Space** or **Esc** closes it.

| Files | What you can do |
| --- | --- |
| PDF | Scroll all pages, type a page number, zoom, fit the width or fit the page |
| PPTX | The same controls, one page per slide |
| DOCX, XLSX | Read the text with headings and lists, or browse the sheets as tables |
| Images | Zoom, pan and rotate, with size and camera details. Rotation never changes the file. |
| Video and audio | Play, seek and set the volume, using the codecs in Windows |
| Markdown, source code, text | Formatted Markdown, coloured code with line numbers |
| CSV, TSV | A table with fixed headers |
| ZIP | The list of contents, without extracting |

| Key in Quick Look | Action |
| --- | --- |
| **Page Up**, **Page Down** | Previous or next page |
| **+**, **-** | Zoom |
| **R** | Rotate a photo |
| **P** | Play or pause |

**Built-in view** and **Office view** appear for Office files when Microsoft Office is installed. The built-in view opens faster and works without Office, but it leaves out charts, animations and some layout. The Office view uses the Microsoft preview handler. If it cannot start, Velocity keeps the built-in view.

Large files show their beginning: 512 KB or 5,000 lines of text, 2,000 CSV rows, 1,000 rows per XLSX sheet or 5,000 archive items. Large photos are scaled to 3,200 pixels on the longer side. The configured preview size limit still applies. Cloud files that are not on this PC show details only.

PDFs, slides, Office files, large photos and media are opened in separate helper processes with limited memory. A damaged file can stop a helper but not Velocity. Files marked as downloaded from the internet are not passed to the Office handler. See [measured preview times](benchmarks/2026-12-23-previews.md).

### Folder actions

Right-click a file or folder in search results or in a folder, or focus it and press **Shift+F10**. Choose **Open**, **Open containing folder**, **Add to Shelf**, or **Copy path**. The top row groups Cut, Copy, Rename and Delete. Delete asks in the middle of the window before it moves anything to the Recycle Bin: **Enter** confirms and **Esc** keeps the files. Right-click the empty space around the files for **New folder**, **Paste**, **Undo**, **Select all**, **Invert selection**, **Refresh** and **Open in Terminal**. Use the arrow keys to move through the menu, **Enter** to choose, or **Esc** to return to the list.

Click selects one item, Ctrl+click adds or removes items, and Shift+click selects a range. Click empty space to clear the selection. Press on empty space, also beside a name in the details view, and draw a box to select what it touches. Ctrl turns the items in the box around, Shift adds them, and Esc brings the old selection back. The list scrolls when the pointer leaves it. Right-clicking a selected item keeps the group. Right-clicking another item targets only that item. Commands that need a single file are dimmed for a group.

### Coming from File Explorer

The usual keys work in the file list:

| Action | Keys |
| --- | --- |
| Copy, cut, paste | <kbd>Ctrl</kbd> + <kbd>C</kbd> / <kbd>X</kbd> / <kbd>V</kbd> |
| Undo, redo | <kbd>Ctrl</kbd> + <kbd>Z</kbd> / <kbd>Y</kbd> |
| Rename in place | <kbd>F2</kbd> |
| Delete to the Recycle Bin | <kbd>Delete</kbd>, then <kbd>Enter</kbd> |
| New folder | <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>N</kbd> |
| Select all | <kbd>Ctrl</kbd> + <kbd>A</kbd> |
| Extend the selection | <kbd>Shift</kbd> + arrows, <kbd>Home</kbd>, <kbd>End</kbd> or <kbd>Page Up</kbd> / <kbd>Page Down</kbd> |
| Go back | <kbd>Backspace</kbd> or <kbd>Alt</kbd> + <kbd>←</kbd> |
| Jump to a name | Start typing it |

The bar above the files has the same actions, followed by Sort, View, Split and Preview. Icons light up when a command can be used. **⋯** has all commands, workspaces and settings. Files cut or copied in File Explorer paste in Velocity, and the other way around. If a name is taken, Velocity asks before anything changes.

[Transfers, drag and drop, batch rename, tags, favorites and the custom toolbar](file-management.md)

In Details view, click **Name**, **Date modified**, **Type**, or **Size** to sort. Click again to reverse the order. Use **View** to choose columns, such as **Date created**. Press **Alt+P** to toggle the preview pane.

Choose **File operations** below the files for a panel in three groups. **Copy and move** works with the clipboard and the other pane, **Change** renames, compresses, organizes and deletes, and **Look closer** has properties, disk usage, SHA-256, identical files and Git status. **Git status** never runs programs that a folder brings along. It says so and stops when the folder’s own Git settings ask for a filter program, and it does not look at uncommitted changes inside submodules. **Organize…** moves files by name, extension, kind, size or age, and shows the list before anything moves. Use **Add to Shelf** in the command palette to keep a reference to selected files. **Downloads reminders** is available from the command palette and the Windows tray menu.

[Phase 8 file tools and validation](phase-8-file-tools.md)

## Find text, screenshots, and copies

Open **Find in files** from Search or from the command palette in Search or Workspace. Choose **Add folder** and select a folder to search. **Content** finds phrases in text and Markdown, shows the matching line, and opens the file with <kbd>Enter</kbd>. **Screenshots** searches text recognized by Windows OCR and shows the source image. **Related** is a local search pilot for paraphrased queries.

Use **Duplicates → Verify duplicates** for a read-only check of matching copies and hard links. Use **Drive catalog → Catalog folder** to keep a list of filenames from a drive you choose. Offline matches are available in **Drive catalog** and open when the same volume and file are available.

[Phase 9 content discovery and validation](phase-9-content-discovery.md)

## Browse folders in the workspace

Search and folder tabs share one window. In a folder the tabs lie in the title bar. Drag the free space beside them to move the window, or double-click it to maximize. Select a folder result and press <kbd>Enter</kbd> or choose **Open in tab**. Press <kbd>Esc</kbd> from the file list or <kbd>Alt</kbd> + <kbd>Space</kbd> to return to the search page. Select a tab or **Resume tab** to continue browsing. Closing the final tab returns you to search.

Choose **Compact** on the search page, or **Compact search bar** under **⋯** in a folder, for a smaller search window. **Expand** restores the previous size. Opening a folder also restores the full window. This mode is separate from the optional app launcher that uses queries starting with `>`.

Double-click a folder to enter it, or use the address field to open any readable folder by its absolute path. Browsing a folder outside your search roots leaves the index unchanged. Folders with more than 100,000 items show a partial-listing status.

Use the breadcrumbs or Back, Forward, and Up to navigate. Click the free part of the address bar to type an address, as in File Explorer. <kbd>Esc</kbd> or a click on the files brings the names back. On a touchpad, move two fingers from left to right to go back and from right to left to go forward. Turn this off with **Settings → Browsing → Swipe with two fingers**. <kbd>Ctrl</kbd> + <kbd>L</kbd> edits the address, <kbd>Ctrl</kbd> + <kbd>T</kbd> opens a new tab with the overview, <kbd>Ctrl</kbd> + <kbd>Tab</kbd> switches tabs, and <kbd>Ctrl</kbd> + <kbd>W</kbd> closes the current tab. <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>T</kbd> reopens a closed tab. Open tabs are above the files. Drag one along the strip to reorder it. <kbd>Ctrl</kbd> + <kbd>1</kbd> to <kbd>Ctrl</kbd> + <kbd>8</kbd> go to a tab, <kbd>Ctrl</kbd> + <kbd>9</kbd> goes to the last one, and <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>Page Up</kbd> or <kbd>Page Down</kbd> moves the open tab. Right-click a tab to duplicate, move or close it, to close the others, or to give it its own window. **Settings → Tabs in the sidebar** brings back the earlier list at the side.

Type in the box beside the address, or press <kbd>Ctrl</kbd> + <kbd>E</kbd>, to search from a folder tab. The results take the place of the folder. **This folder** looks through the open folder and everything inside it, even if it was never indexed. **Everywhere** looks through all indexed drives and folders. Home and This PC start with Everywhere. Press <kbd>Esc</kbd> or the ✕ in the box to return to the folder.

Choose **Filter** or press <kbd>Ctrl</kbd> + <kbd>F</kbd> to enter a filename filter in the current folder, or select **Subfolders** to look in its descendants. Press <kbd>Esc</kbd> to return to the previous folder selection. A subfolder search scans up to 500,000 entries, and an indexed search tab shows up to 1,000 results. Velocity marks incomplete listings in the pane footer.

Choose **Split** for two independent locations and <kbd>F6</kbd> to switch between them. To put open tabs side by side, drag a tab onto the files. Buttons show its four sides and a tint shows the space it will get. Let go on a button, near a side, or on the rim of the window to dock it there, up to four panes. Hold <kbd>Ctrl</kbd> to copy the tab, press <kbd>Esc</kbd> to put it back. Every pane has its own tabs: drop a tab on a pane's strip to add it there, and drag it back up to make it a tab of the window again. A tab dropped on another Velocity window moves there, and one dropped outside gets a window of its own. Drag the line between panes to resize them.

Without a mouse, <kbd>Alt</kbd> + <kbd>Shift</kbd> + <kbd>→</kbd> and <kbd>Alt</kbd> + <kbd>Shift</kbd> + <kbd>↓</kbd> copy the pane to the right or below, and <kbd>Alt</kbd> + <kbd>Shift</kbd> + <kbd>W</kbd> closes it. You can also right-click a tab and choose **Show beside the open tab**. **Unsplit** goes back to one pane, and two joined tabs become two tabs again. The arrows above the second pane swap the sides. **Show in other pane** selects the current result in its containing folder while keeping the search or folder view you started from.

The **overview** opens in every new tab and with <kbd>Alt</kbd> + <kbd>Shift</kbd> + <kbd>Home</kbd>. It has a search field, what you pinned, your folders and favorites, saved workspaces, recent folders, drives with their free space, and tags. Right-click a file or folder and choose **Pin to Overview** to add it. **Customize this page** moves or hides each group. Recent files appear only if you turned them on for the search window. To open the current folder in new tabs instead, turn off **Settings → New tabs open the overview**.

Open **⋯** at the end of the bar above the files and choose **Workspaces**. Enter a name and choose **Save** to keep your tabs, active pane, queries, selections, and scroll positions. The tabs of the last session reopen by themselves. To open a saved workspace, choose **Browse**, open **Workspaces** in the same way and select the saved name. If a folder is unavailable, its pane keeps the address so you can refresh it when it comes back.

### Commands and file selection

Press <kbd>Ctrl</kbd> + <kbd>K</kbd> to search commands. In the workspace, <kbd>Ctrl</kbd> + <kbd>P</kbd> finds a tab, <kbd>Ctrl</kbd> + <kbd>Shift</kbd> + <kbd>P</kbd> lists folders visited in this session, and <kbd>Alt</kbd> + <kbd>P</kbd> toggles the preview. Choose **Settings → Commands → Keyboard shortcuts** to change or remove an action’s binding. Velocity rejects chords already in use or reserved for navigation.

Focus a result and press <kbd>Ctrl</kbd> + <kbd>Space</kbd> to mark it, or use Ctrl+click. Then press <kbd>Shift</kbd> + <kbd>F10</kbd> or right-click to open the file menu. **F2**, **Delete**, **Ctrl+C**, **Ctrl+X** and **Ctrl+Z** also work on a focused result. **Copy path** and **Copy filename** put marked items on separate lines in the order you marked them. **Open containing folder** uses the focused result. With no marks, the copy actions use the focused result too. In a folder, hold <kbd>Ctrl</kbd> with the arrow keys to move without losing the marked items.

### Folder views and places

Use **View** to switch between Extra large, Large and Medium icons, List, Details, and Columns. Each folder remembers its own view. When a list is sorted by date, headings such as **Today** and **Last 7 days** divide it in every view. Details supports optional Date, Date created, Type, and Size columns. The icon views have a slider for the size. Use the same menu to sort by name, modification date, size, or type, use **Sort** for the creation date, to group results by type, and to turn on folder sizes, the preview pane, two panes and hidden items. Columns shows sibling folders beside the current listing. The icon views load thumbnails as they come into view. Select a folder and choose **Calculate folder size** from **File actions** to measure its logical size.

The **Places** sidebar brings together Home, Downloads, your favorites, your tags, available OneDrive locations, and This PC. This PC lists drives, mapped shares, and devices reported by Windows. Network, Libraries, Gallery (when available) and Recycle Bin open inside Velocity. Back and Forward follow the current tab’s history. Network results depend on what Windows can discover. Drag the sidebar edge to resize it or use <kbd>F9</kbd> to collapse and reopen it. Narrow windows initially use a compact rail.

[Windows workspace validation and benchmark results](benchmarks/2026-12-07-phase-7-workspace.md)

## Web bookmarks and paired devices

Open **Web bookmarks** from Places or the command palette. Add an HTTP or HTTPS address and enter a collection name to create it as you add the link. Use the collection picker or search by title, address, or collection. **Edit** can move a link between collections. Select a named collection, then choose **Manage collection** to rename it or move its links to Inbox and remove it. If Inbox already has the same URL, its existing bookmark is kept. Wide windows offer a **Grid** view with local placeholder art.

**Export** writes a timestamped Velocity TOML file to a folder you choose. **Import** adds collections and new links from one of those files. The full import is validated before saving, and repeat imports skip URLs already in the same collection. Bookmarks are stored locally in `web-bookmarks.toml`. **Open** passes the link to your default browser. The bookmark view makes no web requests for artwork.

**Send to paired device** is available from the Files command palette and the local file context menu. **Find devices** checks for KDE Connect on demand. If it is installed elsewhere, choose `kdeconnect-cli.exe` from its installation folder. Select a reachable paired recipient, then choose **Send selected files**. Velocity reviews the recipient and files again before handing off the send. Check KDE Connect for delivery status.

**Browse paired devices** works without a file selection. Find and select a device, then choose **Browse in KDE Connect** when that action is available. The handoff uses KDE Connect’s browse capability and the storage handler set up on the PC. Pairing, authorization, connection errors, and the device’s shared storage appear there. USB phone browsing and copy to PC remain available in **This PC**.

| Location | Listing and preview | Copy or send | Changes to the source |
| --- | --- | --- | --- |
| Local folder | Files lists and previews readable items | Copy, move, and send reviewed local files | Write and recycle where supported. Eject is available for removable drives |
| USB phone | Browse and preview files exposed by the phone | Copy to PC | Read-only |
| Archive | Browse and preview supported entries | Extract to a local folder | Supported archive formats can be edited. Members use archive operations |
| Offline index entry | Saved location and name | Available after reconnecting and resolving the item | Available after reconnecting and resolving the item |
| Paired storage | KDE Connect and the configured storage handler | Through the provider | Through the provider |

## Recycle Shot

Enable **Recycle Shot** in **Settings → Browsing**, then select local files or folders and choose it from the context menu or command palette. Pull the page back and let go to throw it at the bin. Dots show the first part of its way, and they light up when the throw will hit. You can also flick the page upward. Without dragging, click where the ball should come down or aim with <kbd>←</kbd> and <kbd>→</kbd>, then press <kbd>Enter</kbd> or choose **Take shot**. The ball falls, bounces off the rim, the walls and the floor, and counts only when it drops in through the top. The sound toggle controls original release, bounce and landing effects for this session. Try again after a miss, or cancel with **Esc**, also while the ball is in the air. Switching to another window during a throw cancels it. **Recycle directly** uses the reviewed selection and stays available with Windows reduced motion or high contrast. A hit follows your Recycle Bin confirmation setting. The file operation reports when recycling completes. Use **Ctrl+Z** to undo a completed recycle that Velocity can still restore.

## Indexing and settings

Use **Open temporary folder search** from the command palette to open a separate Velocity session for one folder. That session keeps its index, recent searches, workspace state, Shelf and bookmarks in memory. Other applications, Windows previews and any file operations you choose retain their own normal behavior. Quit the temporary instance from its tray menu when you finish.

Velocity indexes every built-in drive by itself, without administrator rights. It leaves out Windows, installed programs, app data and folders that only development tools use, such as `.git`, `node_modules` and build output. A search in an open folder still looks inside those. USB and network drives are searched when you open them and are not indexed by themselves.

Open **Manage folders** to choose what to leave out. **Leave out a folder** removes a folder or a whole drive from the index, and **Search again** brings it back. **Add folder** indexes a USB or network folder, or one that is left out by default. Folders that you removed in earlier versions stay out. Each location can be paused, resumed or retried. In the compact layout, find it under **Index actions**. Ready locations stay searchable while new ones scan or unavailable folders are retried. Pausing or rebuilding the index keeps the last published results available.

Velocity saves the list of each folder, so you can search right after it starts. It then scans the folders again in the background, and the status shows **Updating · Showing last index** until that is done. For those moments, a file you deleted while Velocity was closed can still appear, and a new one can be missing. The lists hold names, dates and sizes. They are stored in `%LOCALAPPDATA%\Velocity\folders` and are not encrypted. Leaving out a location under **Manage folders** deletes its list. [Startup measurements](benchmarks/2026-12-25-startup-indexing.md)

<details>
<summary><strong>Set the shortcut, appearance, or search scope</strong></summary>

Use **Settings → Search → Search shortcut** or **Change shortcut** in the tray to save a new global hotkey. If the hotkey is unavailable, open Velocity with **Show search** in the tray.

Copy [config.example.toml](config.example.toml) to `config.toml` beside the executable for settings you want to manage by hand. Quit from the tray and relaunch after saving.

- **Locations** · Set absolute paths with `search.roots`, add whole drives with `drives.drives`, or filter out paths like `**/node_modules/**` with `excludes.patterns` and `excludes.enabled`.
- **Window** · Set `ui.theme` to `"system"`, `"light"` or `"dark"` for a copy without a theme chosen under **Settings**, choose `ui.max_results` per page, and use `ui.placement = "active_monitor"` to open on the active window’s monitor. The default placement is `"last_position"`.
- **Lower memory use** · Set `ui.software_renderer = true` and restart Velocity. This uses CPU rendering and plain window backgrounds in place of GPU glass effects. An explicit `SLINT_BACKEND` environment setting takes precedence.
- **Keyboard** · Set the initial shortcut with `hotkey.key`. A shortcut saved in the app takes precedence.

Folder choices made in the UI are stored separately. For an offline location, check the path, connection, and permissions before selecting **Retry**. For a configuration error, choose **Edit config** and **Retry**, or **Search a folder for now** to use a temporary session.

</details>

<details>
<summary><strong>Use NTFS snapshots for whole drives</strong></summary>

The default index scans the built-in drives and your added folders at startup with up to eight threads, or two with low-impact indexing, and skips junctions. On a whole local NTFS drive, `search.ntfs_snapshots = true` can reuse a saved snapshot in `%LOCALAPPDATA%\Velocity\index` and replay changes from the drive journal. Velocity checks current directory access before serving restored results and falls back to folder indexing if it can’t read the volume or journal.

With NTFS journal indexing active, search can find a file by a previous filename after a verified rename within the same folder. The result shows the current filename and a **Previously named** label. Velocity keeps up to 256 previous names per drive for the current session and drops ambiguous names when they are reused or the journal can no longer verify them. Type, extension, and path filters apply to the current file.

Try `appeared in Downloads today` or `renamed this session`. An arrival is a file creation or verified move into a folder. An in-place edit leaves its arrival unchanged. Each result shows the event and its local time, and the window shows the observed range for each active NTFS drive. Observation starts with the live index and restarts after a gap such as a disconnected drive. Each drive retains up to 512 recent file events for this session.

</details>

<details>
<summary><strong>Connect the optional Everything backend</strong></summary>

Use this backend for Everything operators such as regex.

```powershell
cargo build --release --locked -p velocity-ui --features everything
```

Set `search.backend = 'everything'` in `config.toml`. Start Everything, then put a compatible `es.exe` beside Velocity or on `PATH`. You can also set `VELOCITY_ES_PATH` to the executable’s full path. The status area shows the executable in use and reports CLI or IPC failures.

</details>
