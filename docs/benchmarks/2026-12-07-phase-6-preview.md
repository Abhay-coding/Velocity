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

## Phase 6.2 timing by format

Velocity starts the timer when Space opens the preview or when the selection changes while the preview is open. It reports the first `AfterRendering` callback for the current file’s readable text, first decoded frame, first archive listing, or rendered image. Loading and stale results produce no sample. Details cards have their own `details` label. To inspect local timings, enable `RUST_LOG=velocity_ui::preview=debug` on a renderer that supports rendering notifications. Each event records the format, trigger, and elapsed microseconds. File paths and contents stay out of the logs.

| First content after Space | Windows desktop run |
| --- | ---: |
| Source text | 71 ms |
| Motion JPEG AVI frame | 70 ms |
| ZIP member listing | 101 ms |
| PNG image | 58 ms |
| JPEG image | 58 ms |
| BMP image | 62 ms |

For the slow-video check, the test holds a real decoded AVI frame before it can reach the UI. It sends Down, waits for the source text to paint, then releases the video. The source painted in **56 ms** after the selection moved, with **zero stale video frames**. The gate makes the finish order reproducible without relying on hardware speed. These figures come from one local run and do not set latency targets.

The ZIP preview shows up to 32 names from the central directory in files up to 8 MiB. It displays names only. The video preview supports Motion JPEG in AVI up to 24 MiB, using the stream and frame layout in Microsoft’s AVI RIFF specification. Other codecs and richer handlers belong to the roadmap’s rich-preview work. [AVI RIFF file reference](https://learn.microsoft.com/en-us/windows/win32/directshow/avi-riff-file-reference)
