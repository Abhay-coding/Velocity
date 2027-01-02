# Choosing files for other apps

**Choose files in Velocity** is part of the app now (ui/src/file_requests). These scripts check it with a desktop acceptance build, which takes the file windows of the named programs only and ignores the saved setting.

    ./tools/picker-trial/catch-test.ps1 -Kind open -Auto pick -Delay 1500 -Film 1.5
    ./tools/picker-trial/catch-test.ps1 -Kind several -Auto several
    ./tools/picker-trial/catch-test.ps1 -Kind save -Auto save:new
    ./tools/picker-trial/catch-test.ps1 -Kind folder -Auto "folder:Ein Ordner"
    ./tools/picker-trial/catch-test.ps1 -Kind open -Auto hang
    node tools/picker-trial/catch-chrome.cjs pick 1500
    ./tools/picker-trial/try-catch.ps1 -Apps chrome.exe

The test app is flash.cs, compiled to target/verification/catch/trial-host.exe. Its window is magenta and a camera counts the frames in which something covered it. The delay keeps Velocity away for that time, so any covered frame would be the window of Windows. The files folder beside it needs velocity-fixture.txt, "zweite, datei.txt" and a folder named Ein Ordner.

The sections below describe earlier experiments that the app does not use.

# Full workspace picker trial

This runs a separate desktop acceptance build. It reads the existing **Open folders in Velocity** registration without changing it. No browser extension or Codex configuration is installed. Start a new test session after changing the setting. The picker cancels pending selections when it observes the setting turn off.

From the repository root in PowerShell, run the first command for a local Chrome page with no upload endpoint. The second command calls the local tool through an ephemeral Codex app-server thread. Use Node, installed Chrome, Playwright and the Codex CLI. The launcher also checks the bundled Node dependencies on the development PC.

    ./tools/picker-trial/try.ps1 -HostApp Chrome -Build
    ./tools/picker-trial/try.ps1 -HostApp Codex

In Chrome click **Choose File**. In the full workspace select velocity-fixture.txt and press Enter. Escape or closing the workspace cancels. The demo returns a single file. Chrome receives the selected file. The Codex tool receives its local path and leaves the chat composer untouched. No model turn is started. The signed-out app server may emit authentication warnings for its background services.

## Scope and limitations

The browser prototype uses Playwright's filechooser event in a separate Chrome profile. It handles one request in the test tab. It has no effect on existing tabs. An optional manual HTTPS trial accepts -Site and -Folder. Use only a trusted site and a folder containing disposable test files. Choosing a file gives that site access to it and the site may upload it immediately. This mode accepts only a main-frame chooser on the supplied origin. Cross-origin, embedded and custom pickers are outside the trial. The local test page was used for verification.

The Codex entry point uses the app-server mcpServer/tool/call method with an isolated MCP server. It cannot rebind the built-in Add button. The MCP server accepts no filename arguments. Its default root is target/verification/pre-dialog/files. The full workspace still has real file operations. Only selections inside the trial root can be returned.

Automated checks run with node tools/picker-trial/chrome.cjs and node tools/picker-trial/test-codex.cjs after building. The automation uses a synthetic row in the local fixture only. Set VELOCITY_TRIAL_OFF=1 for the disabled checks, or VELOCITY_FIXTURE_CANCEL=1 for Chrome cancellation. Unset these variables before manual use.

## Already-open Chrome tabs (experimental)

From the velocity-v0.12.0 worktree, build the acceptance binary with cargo build --locked -p velocity-ui --features desktop-acceptance using the project build environment. Run the following in PowerShell.

    ./tools/picker-trial/extension-test.ps1 -ExistingChrome

Keep the terminal open. In chrome://extensions enable Developer mode and use Load unpacked with the exact folder printed by the script. On a trusted HTTPS test site, click the extension icon once and grant access to that host. This enables existing matching tabs and subsequent page loads. Wait a second for the preference check. Try a plain single file input. Select velocity-fixture.txt and press Enter. The receiving site can immediately upload the file. Use only disposable files in target/verification/pre-dialog/files.

Remove the extension from Chrome before pressing Enter in the terminal to unregister the trial host. Restore Developer mode to its prior state. The test does not install a release. Abruptly terminating PowerShell can leave the temporary HKCU Google Chrome NativeMessagingHosts entry com.velocity.workspace_trial behind.

Only trusted direct clicks in the main frame on single file inputs without accept filters are covered. The host returns up to 128 KiB inside the trial folder. A larger file cancels. File MIME metadata and trusted browser change events are not preserved. Programmatic pickers, multi-select, folders and Save As remain native. Startup and preference propagation have a brief gap. A stale ON click during disable can cancel, with the host rechecking the setting before returning bytes.

Without -ExistingChrome the script needs Playwright and its Chromium browser. The automated test uses disposable profiles and grants loopback access only in a staged copy. It calls the extension activation function in an open tab. It does not test the HTTPS permission prompt, the personal Chrome profile or Codex Add.
