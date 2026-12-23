# File management measurements

[Back to managing files](../file-management.md)

Measured on 23 December 2026 in the real window of a debug build on Windows 11, on an NVMe SSD, with very small files. A release build has not been measured. The longest wait is how long the window took to answer while the work was running.

| Action | Files | Time | Longest wait |
| :--- | ---: | ---: | ---: |
| Open a folder | 30,000 | 0.25 s | 55 ms |
| Select everything | 30,000 | 0.18 s | not measured |
| Filter the folder by name | 30,000 | 0.12 s | 72 ms |
| Copy to another folder | 3,000 | 17.4 s | 218 ms |
| Undo that copy | 3,000 | 9.5 s | not measured |
| Read names for a batch rename | 2,000 | 0.63 s | not measured |
| Preview the new names | 2,000 | 0.07 s | not measured |
| Rename | 2,000 | 4.2 s | 53 ms |

Each value comes from one run. Every copied file is staged and published under its final name, and the folders above it are held open meanwhile. For very small files, that costs more than the data itself.
