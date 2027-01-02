# Runs the plain test app once, with or without the catcher, and prints what both saw.
# Only the test app's own process is caught. Files come from target/verification/catch/files.
param([string]$Auto = '', [ValidateSet('open','several','save','folder','message')][string]$Kind = 'open', [int]$Delay = 0, [double]$Film = 3, [string]$Exe = 'target/debug/velocity-ui.exe', [switch]$Off, [switch]$Strip)
$ErrorActionPreference = 'Stop'
Push-Location (Join-Path $PSScriptRoot '../..')
try {
    $d = (Resolve-Path target/verification/catch).Path
    $env:VELOCITY_TRIAL_CATCH = 'trial-host.exe'
    $env:VELOCITY_TRIAL_AUTO = $Auto
    $env:VELOCITY_TRIAL_DELAY = "$Delay"
    if ($Strip) { $env:VELOCITY_TRIAL_STRIP = '1' }
    Add-Type -Namespace T -Name W -MemberDefinition @'
[DllImport("user32.dll",CharSet=CharSet.Unicode)] public static extern IntPtr FindWindowW(string c,string t);
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr w,out uint p);
[DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr w,uint m,IntPtr a,IntPtr b);
[DllImport("user32.dll",CharSet=CharSet.Unicode)] public static extern IntPtr GetPropW(IntPtr w,string n);
[DllImport("user32.dll")] public static extern int GetWindowLongW(IntPtr w,int i);
[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr w);
public struct R { public int L, T, Ri, B; }
[DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr w,out R r);
'@
    if (!$Off) {
        $v = Start-Process $Exe -ArgumentList '--temporary-folder', "`"$d\files`"" -PassThru -RedirectStandardError "$d\catch.txt" -RedirectStandardOutput "$d\catch-out.txt"
        for ($i = 0; $i -lt 150 -and !(Select-String -Quiet -SimpleMatch 'listening=true' "$d\catch.txt"); $i++) { Start-Sleep -Milliseconds 100 }
        Start-Sleep -Milliseconds 500
    }
    $p = Start-Process "$d\trial-host.exe" -ArgumentList 'host', $Kind, $Film, "`"$d\files`"" -PassThru -RedirectStandardOutput "$d\host.txt"
    $title = switch ($Kind) { 'save' { 'Save As' } 'folder' { 'Select Folder' } default { 'Open' } }
    $wait = [Math]::Max($Film, 3) + 6
    $until = (Get-Date).AddSeconds($wait)
    while ((Get-Date) -lt $until -and !$p.HasExited) { Start-Sleep -Milliseconds 100 }
    if (!$p.HasExited) {
        # A dialog that is still there has to be the app's own again.
        $w = [T.W]::FindWindowW('#32770', $title); $o = 0; [void][T.W]::GetWindowThreadProcessId($w, [ref]$o)
        if ($o -eq $p.Id) {
            $r = New-Object T.W+R; [void][T.W]::GetWindowRect($w, [ref]$r)
            "LEFT visible=$([T.W]::IsWindowVisible($w)) marked=$([T.W]::GetPropW($w,'Velocity.Hidden.Trial') -ne 0) layered=$(([T.W]::GetWindowLongW($w,-20) -band 0x80000) -ne 0) at=$($r.L),$($r.T)"
            Add-Type -AssemblyName System.Drawing
            $b = New-Object Drawing.Bitmap 1700, 1000; $g = [Drawing.Graphics]::FromImage($b); $g.CopyFromScreen(0, 0, 0, 0, $b.Size); $b.Save("$d\left.png"); $g.Dispose(); $b.Dispose()
            [void][T.W]::PostMessageW($w, 0x111, [IntPtr]2, [IntPtr]0)
        }
        if (!$p.WaitForExit(4000)) { $p.Kill(); 'HOST had to be stopped' }
    }
    Get-Content "$d\host.txt"
    if (!$Off) { Get-Content "$d\catch.txt" | Select-String '^(TRIAL|STEP)' | ForEach-Object { $_.Line } }
} finally {
    if ($v -and !$v.HasExited) { Stop-Process -Id $v.Id }
    Remove-Item env:VELOCITY_TRIAL_* -ErrorAction SilentlyContinue
    Pop-Location
}
