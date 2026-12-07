# Phase 7 workspace validation

Run `pwsh -NoProfile -File tools/verify-desktop-controls.ps1` from a standard-user Windows session. The harness creates disposable folders, starts Velocity in a separate process, and repeats the workspace restore in a fresh process. It covers 12-tab navigation, shortcut conflicts, selection order and Unicode, split panes, folder views, Places, and a saved workspace with an unavailable folder.

## Local measurements

The test PC ran Windows 26H2 build 26300.10075 and Explorer 10.0.26100.10068. Velocity was built from the Phase 7 workspace branch with Rust 1.97.1 and the desktop acceptance feature.

| Exercise | Result |
| --- | --- |
| Projects task in Velocity | 286 ms from the indexed PDF query through revealing its parent, sorting the folder, previewing the neighboring text file, and returning to the original result. The selected PDF path matched the fixture. |
| Projects fixture in Windows Explorer | 1,675 ms from opening a new Explorer window to seeing the fixture folder. Explorer listed four items, sorted by modification date, and selected the same PDF by full path. |
| First visible grid thumbnail | 151 ms in an 81-image folder. The last image was first requested after scrolling to it. The file marked offline showed its fallback icon. |
| Rendered grid scroll intervals | p95 42.0 ms and p99 55.3 ms across 59 intervals. The timer records completed frames and includes scheduling between simulated scroll inputs. |
| Local folder while another read was held | 41 ms to settle four items while a separate worker remained blocked behind the test gate. |
| Process memory across cached tabs | The 100% workspace-only run increased by about 412 KiB per cached 800-item tab across eight tabs. Full-suite samples fluctuated as other work completed, so this is a single-process estimate. |

The Explorer and Velocity timings have different start and end points. They describe the observed runs and do not support an app-speed comparison. The blocked-read fixture uses a deterministic local delay. It exercises completion ordering and responsiveness without contacting a network share.

## Repeating the comparison

Use the same Projects layout, containing `Assets`, `Sibling`, `workspace-project report.pdf` and `workspace-project notes.txt`. Give the notes a distinctly earlier modification date. Start each app from an equivalent warm or cold state. Find the PDF, reveal its parent, sort by date, preview the notes, and return to the selected PDF. Log the elapsed time, exact selected path, wrong opens, and resulting keyboard focus. Alternate app order for first-time and experienced participants.

Workspace-only checks passed at 100%, 150%, and 200%. To repeat them, run the harness with `-WorkspaceViews -Scale 1.0`, `-WorkspaceViews -Scale 1.5`, and `-WorkspaceViews -Accessibility`. The last run uses `2.0`, high-contrast colors, and reduced motion in a disposable process. Use Windows contrast themes and Narrator for the separate manual accessibility pass.

The full suite passed at the desktop's native scale. A forced 150% full-suite run timed out in the compact preview fixture before it reached the workspace checks. The workspace-only mode exercises the places rail, selection, scrolling, views, and appearance directly.

The three-app participant comparison and real UNC measurement remain open. RustyFiles should be run in an isolated Windows VM because its current first-run behavior can change the default folder opener. Explorer-replacement checks involving drag-and-drop, recycle/restore, and cross-pane writes follow the Phase 8 file operations. [RustyFiles release notes](https://github.com/gelenmedya/rustyfiles/releases/tag/v1.1.4)
