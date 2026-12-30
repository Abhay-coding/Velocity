#Requires -Version 7.0
param(
    [Parameter(Mandatory)] [string]$Directory,
    [ValidatePattern('^\\\\[^\\]+\\[^\\]+(?:\\.*)?$')]
    [string]$OfflineRoot = '\\localhost\VelocityBaselineMissingShare'
)

$ErrorActionPreference = 'Stop'
$fixture = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Directory)
if (Test-Path -LiteralPath $fixture) { throw "Fixture directory already exists: $fixture" }
Add-Type -AssemblyName System.Drawing

$null = New-Item -ItemType Directory -Path $fixture
$root = Join-Path $fixture 'corpus'
$files = [ordered]@{
    'Acme/2026/Quarterly Budget.md' = @'
# Acme quarterly budget

The north loading bay opens at 06:45 on delivery days. Keep the new signage
under facilities and reserve INR 18,500 for the ramp inspection.
'@
    'Orion/2026/Quarterly Budget.md' = @'
# Orion quarterly budget

Move the warehouse lighting replacement into the September maintenance window.
Keep two spare fixtures for the night crew and update the supplier quote.
'@
    'Acme/2026/Quarterly Budget Draft.md' = @'
# Acme quarterly budget draft

Delivery times are provisional. Confirm the loading bay schedule with operations
before sending the revised estimate to the carrier.
'@
    'Orion/2026/予算-配送.csv' = @'
item,owner,cost_inr
Ramp inspection,Facilities,18500
Loading bay signs,Operations,2400
'@
}
foreach ($relativePath in $files.Keys) {
    $path = Join-Path $root $relativePath
    $null = [IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($path))
    [IO.File]::WriteAllText($path, $files[$relativePath])
}

$bitmap = [Drawing.Bitmap]::new(640, 360)
try {
    $graphics = [Drawing.Graphics]::FromImage($bitmap)
    $font = [Drawing.Font]::new('Segoe UI', 24)
    try {
        $graphics.Clear([Drawing.Color]::WhiteSmoke)
        $graphics.FillRectangle([Drawing.Brushes]::SteelBlue, 60, 120, 520, 160)
        $graphics.FillRectangle([Drawing.Brushes]::DarkOrange, 390, 155, 130, 90)
        $graphics.DrawString('Acme receiving floor plan', $font, [Drawing.Brushes]::Black, 56, 32)
        $graphics.DrawString('Bay 2', $font, [Drawing.Brushes]::Black, 401, 176)
        $bitmap.Save((Join-Path $root 'Acme/2026/Receiving Floor Plan.png'), [Drawing.Imaging.ImageFormat]::Png)
    } finally {
        $font.Dispose()
        $graphics.Dispose()
    }
} finally {
    $bitmap.Dispose()
}

$archivePath = 'Acme/2026/Receiving Handoff.zip'
$members = [ordered]@{
    'docs/shift-notes.txt' = 'The incoming driver should call the gate desk before backing into Bay 2.'
    'docs/予算-配送.csv' = $files['Orion/2026/予算-配送.csv']
}
$zip = [IO.Compression.ZipFile]::Open((Join-Path $root $archivePath), [IO.Compression.ZipArchiveMode]::Create)
try {
    foreach ($name in $members.Keys) {
        $writer = [IO.StreamWriter]::new($zip.CreateEntry($name).Open())
        try { $writer.Write($members[$name]) } finally { $writer.Dispose() }
    }
} finally {
    $zip.Dispose()
}

$pagePaths = @(
    foreach ($number in 1..105) {
        'Paging/dispatch-{0:D3}.txt' -f $number
    }
)
$folder = 'Paging/dispatch-z-archive'
$null = [IO.Directory]::CreateDirectory((Join-Path $root $folder))
foreach ($relativePath in $pagePaths) {
    [IO.File]::WriteAllText((Join-Path $root $relativePath), "Dispatch log for $([IO.Path]::GetFileNameWithoutExtension($relativePath)).")
}

$manifest = [ordered]@{
    root = 'corpus'
    unavailable_unc = $OfflineRoot
    tasks = @(
        @{ query = '"quarterly budget.md"'; paths = @('Acme/2026/Quarterly Budget.md', 'Orion/2026/Quarterly Budget.md'); open = 'Orion/2026/Quarterly Budget.md' }
        @{ query = 'quarterly budget'; paths = @('Acme/2026/Quarterly Budget Draft.md', 'Acme/2026/Quarterly Budget.md', 'Orion/2026/Quarterly Budget.md'); open = 'Acme/2026/Quarterly Budget Draft.md' }
        @{ query = '予算-配送'; paths = @('Orion/2026/予算-配送.csv'); open = 'Orion/2026/予算-配送.csv' }
        @{ query = 'receiving floor plan'; paths = @('Acme/2026/Receiving Floor Plan.png'); open = 'Acme/2026/Receiving Floor Plan.png'; preview_answer = 'Bay 2' }
        @{ query = 'receiving handoff'; paths = @($archivePath); open = $archivePath; members = @($members.Keys); intended_member = 'docs/shift-notes.txt' }
        @{ phrase = 'north loading bay opens at 06:45'; open = 'Acme/2026/Quarterly Budget.md' }
        @{ query = 'dispatch'; ordered_paths = $pagePaths + @($folder); folder = $folder; first_page_count = 100; total = 106 }
    )
}
$manifest | ConvertTo-Json -Depth 6 | Set-Content -LiteralPath (Join-Path $fixture 'manifest.json') -Encoding utf8
$roots = ConvertTo-Json -InputObject @($root, $OfflineRoot) -Compress
@('[search]', 'only_roots = true', "roots = $roots", '', '[ui]', 'max_results = 100') |
    Set-Content -LiteralPath (Join-Path $fixture 'config.toml') -Encoding utf8
Join-Path $fixture 'manifest.json'
