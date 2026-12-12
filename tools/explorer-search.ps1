[CmdletBinding(SupportsShouldProcess)]
param(
    [Parameter(Mandatory)][string]$Executable,
    [switch]$Remove
)
$ErrorActionPreference = 'Stop'
$exe = [IO.Path]::GetFullPath($Executable)
if (!$Remove -and !(Test-Path -LiteralPath $exe -PathType Leaf)) {
    throw "Velocity executable missing at $exe"
}
$parent = 'HKCU:\Software\Classes\Directory\shell'
$key = "$parent\Velocity.SearchFolder"
$command = '"{0}" --search-folder "%1"' -f $exe
if (Test-Path -LiteralPath $key) {
    if ((Get-Item -LiteralPath "$key\command").GetValue('') -cne $command) {
        throw 'Another installation owns this Explorer action.'
    }
    if ($Remove -and $PSCmdlet.ShouldProcess($key, 'Remove Velocity folder search')) {
        Remove-Item -LiteralPath "$key\command"
        Remove-Item -LiteralPath $key
    }
} elseif (!$Remove -and $PSCmdlet.ShouldProcess($key, 'Register Velocity folder search')) {
    if (!(Test-Path -LiteralPath $parent)) {
        $null = New-Item -Path $parent -Force
    }
    $null = New-Item -Path $key -Value 'Search this folder with Velocity'
    try {
        $null = New-Item -Path "$key\command" -Value $command
    } catch {
        Remove-Item -LiteralPath $key
        throw
    }
}
