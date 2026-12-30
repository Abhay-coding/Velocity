param(
    [Parameter(Mandatory)][string]$Executable,
    [Parameter(Mandatory)][string]$FixtureRoot,
    [Parameter(Mandatory)][string]$Stage,
    [Parameter(Mandatory)][ValidateSet('Seed','Logon','Offline')][string]$Pass,
    [switch]$Ntfs,
    [ValidateSet('winit-femtovg','winit-software')][string]$Renderer = 'winit-femtovg'
)

$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path -LiteralPath $Executable).Path
$fixture = (Resolve-Path -LiteralPath $FixtureRoot).Path
$stagePath = [IO.Directory]::CreateDirectory($ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Stage)).FullName
if ($Ntfs) {
    if ($fixture -notmatch '^[A-Z]:\\$') { throw 'NTFS acceptance needs the root of a disposable volume.' }
    $volume = Get-Volume -DriveLetter $fixture[0]
    if ($volume.FileSystemLabel -notin 'VelocityM12','VelocityM6A','VelocityM6B') {
        throw 'The fixture volume did not have a Velocity acceptance label.'
    }
}
$sample = Join-Path $fixture 'phase54-test'
$before = Join-Path $sample 'phase54-warm-before.txt'
$after = Join-Path $sample 'phase54-warm-after.txt'
$opened = if ($Pass -eq 'Offline') { $after } else { $before }

$stdout = Join-Path $stagePath "$Pass.log"
$stderr = Join-Path $stagePath "$Pass.err"
$binary = Join-Path $stagePath 'velocity-warm-launch.exe'
if ($Pass -eq 'Seed') {
    if (Test-Path -LiteralPath $sample) { throw 'Use a new warm-launch fixture directory.' }
    $null = [IO.Directory]::CreateDirectory($sample)
    [IO.File]::WriteAllText($before, 'Velocity warm-launch acceptance')
    Copy-Item -LiteralPath $exe -Destination $binary
    $roots = ConvertTo-Json -InputObject @($fixture) -Compress
    [IO.File]::WriteAllLines((Join-Path $stagePath 'config.toml'), [string[]]@(
        '[search]', 'only_roots = true', "roots = $roots", "ntfs_snapshots = $($Ntfs.IsPresent.ToString().ToLowerInvariant())",
        '[hotkey]', 'key = "Ctrl+Shift+F9"'
    ))
    # Nothing opens over the search, and the real Start menu stays as it is.
    [IO.File]::WriteAllText((Join-Path $stagePath 'appearance.toml'), "welcomed = true`ntoured = true`nstart_menu = true`n")
} elseif ($Pass -eq 'Offline') {
    if (Test-Path -LiteralPath $after) { throw 'The offline rename has already been exercised.' }
    Move-Item -LiteralPath $before -Destination $after
}

if (!('WarmLaunchWindow' -as [type])) {
Add-Type -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;
public static class WarmLaunchWindow {
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint process);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
    private delegate bool WindowVisitor(IntPtr window, IntPtr data);
    [DllImport("user32.dll")] private static extern bool EnumWindows(WindowVisitor visitor, IntPtr data);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] private static extern int GetWindowText(IntPtr window, StringBuilder text, int capacity);

    public static IntPtr SearchWindow(uint pid) {
        var match = IntPtr.Zero;
        EnumWindows(delegate(IntPtr window, IntPtr data) {
            uint owner;
            GetWindowThreadProcessId(window, out owner);
            if (owner != pid || !IsWindowVisible(window)) return true;
            var title = new StringBuilder(128);
            GetWindowText(window, title, title.Capacity);
            if (title.ToString() != "Velocity Search") return true;
            match = window;
            return false;
        }, IntPtr.Zero);
        return match;
    }
    [DllImport("user32.dll", SetLastError=true)] public static extern bool PostMessage(IntPtr hwnd, uint message, IntPtr wParam, IntPtr lParam);
    [DllImport("user32.dll", SetLastError=true)] private static extern uint SendInput(uint count, Input[] inputs, int size);

    [StructLayout(LayoutKind.Sequential)]
    private struct Input { public uint Type; public InputUnion Data; }
    [StructLayout(LayoutKind.Explicit)]
    private struct InputUnion {
        [FieldOffset(0)] public KeyboardInput Key;
        [FieldOffset(0)] public MouseInput Mouse;
    }
    [StructLayout(LayoutKind.Sequential)]
    private struct KeyboardInput { public ushort Vk, Scan; public uint Flags, Time; public UIntPtr Extra; }
    [StructLayout(LayoutKind.Sequential)]
    private struct MouseInput { public int X, Y; public uint Data, Flags, Time; public UIntPtr Extra; }

    private static Input Key(ushort vk, ushort scan, uint flags) {
        return new Input { Type = 1, Data = new InputUnion { Key = new KeyboardInput { Vk = vk, Scan = scan, Flags = flags } } };
    }
    private static void Send(List<Input> inputs) {
        if (SendInput((uint)inputs.Count, inputs.ToArray(), Marshal.SizeOf(typeof(Input))) != inputs.Count)
            throw new Win32Exception(Marshal.GetLastWin32Error());
    }
    public static void Shortcut() {
        Send(new List<Input> { Key(17, 0, 0), Key(16, 0, 0), Key(120, 0, 0), Key(120, 0, 2), Key(16, 0, 2), Key(17, 0, 2) });
    }
    public static void Query(string text) {
        var input = new List<Input>();
        foreach (char c in text) {
            input.Add(Key(0, c, 4));
            input.Add(Key(0, c, 6));
        }
        Send(input);
    }
    public static void Open() { Send(new List<Input> { Key(13, 0, 0), Key(13, 0, 2) }); }

}
"@
}
function Wait-For([scriptblock]$Condition, [string]$Purpose, [int]$Timeout = 35) {
    $deadline = [DateTime]::UtcNow.AddSeconds($Timeout)
    do {
        if (& $Condition) { return }
        Start-Sleep -Milliseconds 10
    } while ([DateTime]::UtcNow -lt $deadline -and !$process.HasExited)
    if ($process.HasExited) {
        $diagnostic = Get-Content -LiteralPath $stderr -Tail 10 -ErrorAction SilentlyContinue
        throw "Velocity exited with code $($process.ExitCode) before $Purpose. $diagnostic"
    }
    throw "Timed out waiting for $Purpose."
}
function Read-Log {
    if (Test-Path -LiteralPath $stdout) { Get-Content -LiteralPath $stdout }
}

$previousLocal = $env:LOCALAPPDATA
$previousLog = $env:RUST_LOG
$previousBackend = $env:SLINT_BACKEND
$process = $null
try {
    $env:LOCALAPPDATA = [IO.Directory]::CreateDirectory((Join-Path $stagePath 'profile')).FullName
    $env:RUST_LOG = 'velocity_ui=debug,velocity_native=info,warn'
    $env:SLINT_BACKEND = $Renderer
    $explorer = Get-Process explorer | Where-Object SessionId -EQ ([Diagnostics.Process]::GetCurrentProcess().SessionId) | Select-Object -First 1
    $process = Start-Process -FilePath $binary -WorkingDirectory $stagePath -WindowStyle Normal -PassThru -RedirectStandardOutput $stdout -RedirectStandardError $stderr
    Wait-For { [WarmLaunchWindow]::SearchWindow($process.Id) -ne [IntPtr]::Zero } 'the search window' 120
    $window = [WarmLaunchWindow]::SearchWindow($process.Id)
    if (![WarmLaunchWindow]::PostMessage($window, 0x10, [IntPtr]::Zero, [IntPtr]::Zero)) {
        throw 'Could not close the fixture window to the tray.'
    }
    Wait-For { ![WarmLaunchWindow]::IsWindowVisible($window) } 'the window to hide'
    $start = [DateTimeOffset]::UtcNow
    [WarmLaunchWindow]::Shortcut()
    Wait-For {
        [uint32]$foreground = 0
        $null = [WarmLaunchWindow]::GetWindowThreadProcessId([WarmLaunchWindow]::GetForegroundWindow(), [ref]$foreground)
        $foreground -eq $process.Id -and [WarmLaunchWindow]::SearchWindow($process.Id) -ne [IntPtr]::Zero
    } 'Windows to dispatch Ctrl+Shift+F9 and show search'
    $query = [IO.Path]::GetFileNameWithoutExtension($opened)
    [WarmLaunchWindow]::Query($query)
    Wait-For { Read-Log | Select-String -Quiet 'First search page delivered to UI' } 'the search result'
    [WarmLaunchWindow]::Open()
    Wait-For { Read-Log | Select-String -Quiet ('Opened search result.*' + [regex]::Escape($opened)) } 'Velocity to open the exact fixture'
    $lines = @(Read-Log)
    $openLine = $lines | Where-Object { $_ -match 'Opened search result' -and $_.Contains($opened) } | Select-Object -Last 1
    $timestamp = [regex]::Match($openLine, '\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d+Z')
    if (!$timestamp.Success) { throw 'Velocity did not log a timestamp for opening the expected fixture.' }
    $done = [DateTimeOffset]::Parse($timestamp.Value, [Globalization.CultureInfo]::InvariantCulture)
    $sinceShell = if ($explorer) { ($start.LocalDateTime - $explorer.StartTime).TotalSeconds } else { -1 }
    if ($Ntfs -and $Pass -ne 'Seed' -and !($lines | Select-String -Quiet 'Restored NTFS snapshot')) {
        throw 'The measured process did not restore an NTFS snapshot.'
    }
    'warm-launch pass={0} hotkey-to-open-ms={1:F1} explorer-to-hotkey-s={2:F1}' -f $Pass, ($done - $start).TotalMilliseconds, $sinceShell
    $lines | Where-Object { $_ -match 'Restored NTFS snapshot|First searchable root published' }
    if ($Ntfs -and $Pass -eq 'Seed') {
        $cache = Join-Path $env:LOCALAPPDATA 'Velocity/index'
        Wait-For { (Test-Path -LiteralPath $cache) -and @(Get-ChildItem -LiteralPath $cache -Filter '*.snapshot').Count -gt 0 } 'a saved NTFS snapshot'
    }
} finally {
    if ($process -and !$process.HasExited) { $process.Kill(); $process.WaitForExit() }
    if ($process) { $process.Dispose() }
    $env:LOCALAPPDATA = $previousLocal
    $env:RUST_LOG = $previousLog
    $env:SLINT_BACKEND = $previousBackend
}
