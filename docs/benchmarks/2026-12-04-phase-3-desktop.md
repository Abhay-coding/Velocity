# Windows desktop checks for steps 3.5 through 3.8

The earlier [setup checks](2026-12-04-phase-3-setup.md) cover steps 3.1 through 3.4.

| Step | Verification | Open acceptance |
| --- | --- | --- |
| 3.5 Empty results | The Windows desktop harness distinguished a true miss, an excluded configured root, an offline root, and a Files/Folders filter mismatch. It verified the targeted retry and filter reset by keyboard. | An uncoached participant observation using those cases. |
| 3.6 Everything diagnostics | Executable fixtures tested unsupported syntax, missing IPC, successful rows with an unavailable count, and a valid zero-match response. The optional UI feature compiled and the adapter passed Clippy with warnings denied. [ES exit codes](https://www.voidtools.com/support/everything/command_line_interface/) | Retest the earlier installed ES executable. It was absent from PATH and the standard locations on this host. |
| 3.7 Active monitor | The Windows harness moved search to a real alternate display, restored a fixture window whose former bounds were off-screen, and checked query focus after the move settled. A geometry test covered a monitor left of the primary display and an oversized window. | A physical display disconnect and a transition between displays with different DPI settings. |
| 3.8 Accessible controls | The standard desktop suite passed at wide and compact sizes. The accessibility run passed keyboard search, scope, selection, and the full path at 200% application scale with 150% text, high contrast, and reduced motion. External Windows UI Automation found the query, result count, selected name and location, root scope, visible Open button, and exact read-only full path. [High contrast](https://learn.microsoft.com/en-us/windows/win32/winauto/high-contrast-parameter) · [Windows text scaling](https://learn.microsoft.com/en-us/windows/apps/develop/input/text-scaling) · [Slint live regions](https://docs.slint.dev/latest/docs/slint/reference/common/#accessible-live-region) | The desktop harness confirmed keyboard focus inside the full path field. External UI Automation reported no field focus when opening it through the accessibility API. Confirm live announcements and focus in a full Narrator session, then cover content preview when step 6.1 adds it. |

Run the standard desktop suite and the separate accessibility scenario. The second run uses 200% application scaling, a high-contrast fixture palette, reduced motion, and 150% text size without changing Windows settings.

```powershell
cargo test --locked --workspace --all-features
cargo clippy --locked -p velocity-everything --all-targets -- -D warnings
pwsh -NoProfile -File tools/verify-desktop-controls.ps1
pwsh -NoProfile -File tools/verify-desktop-controls.ps1 -Accessibility
```
