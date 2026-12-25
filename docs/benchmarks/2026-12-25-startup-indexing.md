# Startup indexing measurements

[Back to using Velocity](../usage.md)

Measured on 25 December 2026 on Windows 11 with 20 logical processors and an NVMe SSD, with an optimized build of the index alone. The files were already in the Windows file cache, so the first start after a reboot takes longer. **Before** is the version that used one thread and saved nothing.

| Folder | Files and folders | Before | First start | Later starts | Later starts, checked again |
| :--- | ---: | ---: | ---: | ---: | ---: |
| User folder | 622,515 | about 7 s | 1.2 s | 0.24 s | 1.6 s |
| Projects, with very deep folders | 1,006,110 | 48 s | 8.1 s | 0.9 s | 10 s |

The first three times end when the folder can be searched. The last one ends when the background scan has confirmed the list. **Before** covers the projects folder without the default exclusions, which adds 131,560 files and folders. For the user folder it includes one search for everything.

Both versions found the same files in the same order in five real folders with 1.27 million files and folders, including OneDrive, `Program Files` and `AppData`.

While a saved list is checked, both lists are in memory. For the user folder, the highest use of memory was 307 MB instead of 164 MB. The saved list of the projects folder takes 39 MB on the disk.

To measure a folder of your own:

```powershell
cargo run --release -p velocity-native --example startup_bench -- "C:\Users\you" 3 "C:\an\empty\folder"
```
