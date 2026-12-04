# Windows setup checks for steps 3.1 through 3.4

## 3.1 Folder setup

A fresh Windows copy opened the intended fixture after the first choice in the native folder picker. The scripted choice-to-open run took 7.47 seconds, including desktop automation. Adding a second folder indexed both. Relaunch restored both folders. Removing the first folder persisted the change and the second folder still opened its expected file. Provider tests also confirmed that ready roots stay searchable while a scope change removes old matches. Existing `config.toml` stays separate from the folder preferences. The first-run workflow still needs an uncoached participant timing trial from ZIP extraction.

## 3.2 Configuration recovery

A malformed TOML file opened Velocity's recovery window with a line and column diagnostic. **Edit config** opened the fixture in Notepad. Retry kept the recovery window open until the file was corrected, then started normal search and opened the intended path. The corrected configuration, including its custom preferences and comment, stayed byte-for-byte intact. The temporary session indexed its chosen folder while preserving the malformed file and saved scope settings.

## 3.3 Global shortcut setup

A separate Windows process reserved `Ctrl+Shift+F10`. Velocity showed a conflict and accepted `Ctrl+Shift+F9` as a replacement. The saved value took precedence over `config.toml`. The desktop harness confirmed hide and show after restart and after changing the test window's keyboard layout, using messages posted to the registered Windows thread. Synthetic physical keystrokes timed out on this host with both test combinations. The actual keystroke acceptance remains open.

## 3.4 Per-folder index controls

The desktop harness verified a folder can be paused and resumed on its own and that the folder row retains the last successful update while paused. The provider tests verify that an unavailable root stays paused when its path returns, another folder continues updating, and resuming the paused root publishes the renamed entry and correct counts. These tests used local fixtures. The elevated SMB run is awaiting Windows approval.

Run `cargo test --locked --workspace --all-features` for workspace checks and `pwsh -NoProfile -File tools/verify-desktop-controls.ps1 -DefaultHotkey -SavedShortcut 'Ctrl+Shift+F11'` for the desktop checks. Add `-PhysicalHotkey` to exercise physical-key simulation. The elevated [temporary SMB fixture](../../tools/verify-folder-reconnect.ps1) exercises disconnect and reconnect over Windows file sharing.
