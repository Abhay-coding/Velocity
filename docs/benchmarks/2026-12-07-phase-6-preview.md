# Phase 6.1 selection preview

Run the Windows desktop checks from a standard-user PowerShell session.

```powershell
pwsh -NoProfile -File tools/verify-desktop-controls.ps1
```

The test runs the native window with an isolated folder index and dispatches keyboard events through Slint. In a 650 px compact window, it types a two-word query, compares three files named `preview notes.txt`, closes the preview with Escape, and verifies the selected path passed to the app’s open handler.

| Measurement | Observed on December 7, 2026 |
| --- | ---: |
| Space to first painted text preview | 176 ms |
| Space through identifying the third copy by its content | 333 ms |
| Wrong opens | 0 |

First paint is recorded by the renderer’s after-rendering callback. The identification time includes scripted arrow presses and polling for each file’s distinguishing text. Both timings come from one local run.

The test also checks the docked preview, quickly moves away from a 3400 × 2400 PNG, and checks that the older image cannot replace the selected text. It verifies metadata fallback for a binary, an exclusively locked file, and a file marked offline. It renames the PNG after previewing it to confirm the loader released the file handle. After deleting the selected text file, it checks that the preview closes and Enter cannot open the old path.
