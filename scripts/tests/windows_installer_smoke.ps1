# For a disposable Windows release runner only. Never install over a user's copy.
param(
    [Parameter(Mandatory)][string]$ArtifactDir,
    [Parameter(Mandatory)][string]$Tag,
    [Parameter(Mandatory)][ValidateSet('stable', 'nightly')][string]$Channel,
    [Parameter(Mandatory)][string]$Binary
)
$ErrorActionPreference = 'Stop'
$product = if ($Channel -eq 'nightly') { 'BMCBL Nightly' } else { 'BMCBL' }
$key = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\$product"
$shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) "$product.lnk"
if ((Test-Path -LiteralPath $key) -or (Test-Path -LiteralPath $shortcut)) { throw 'Test refuses to touch an existing installation' }
$base = (New-TemporaryFile).FullName
Remove-Item -LiteralPath $base
$dest = Join-Path $base '自选目录 with spaces'
New-Item -ItemType Directory -Path $dest -Force | Out-Null
$setup = (Resolve-Path (Join-Path $ArtifactDir "BMCBL-windows-x86_64-$Tag-setup.exe")).Path
$uninstaller = Join-Path $dest 'Uninstall-BMCBL.exe'
$exe = Join-Path $dest 'BMCBL.exe'
$sentinel = Join-Path $dest 'keep-this-world.txt'
Set-Content -LiteralPath $sentinel -Value 'retain'
function Invoke-Checked([string]$Program, [string]$Arguments) {
    $p = Start-Process -FilePath $Program -ArgumentList $Arguments -PassThru -Wait -WindowStyle Hidden
    if ($p.ExitCode -ne 0) { throw "$Program exited $($p.ExitCode)" }
}
try {
    # NSIS /D= is the final unquoted argument and includes the entire tail.
    Invoke-Checked $setup "/S /D=$dest"
    if ((Get-FileHash $exe).Hash -ne (Get-FileHash $Binary).Hash) { throw 'Installed binary mismatch' }
    if ((Get-ItemPropertyValue -LiteralPath $key -Name InstallLocation) -ne $dest) { throw 'Wrong registered install directory' }
    if (-not (Test-Path -LiteralPath $shortcut)) { throw 'Start Menu shortcut missing' }
    # _?= runs the uninstaller in place: wait for the actual uninstall process.
    Invoke-Checked $uninstaller "/S _?=$dest"
    if ((Test-Path -LiteralPath $exe) -or (Test-Path -LiteralPath $key) -or (Test-Path -LiteralPath $shortcut)) { throw 'Uninstall incomplete' }
    if ((Get-Content -LiteralPath $sentinel) -ne 'retain') { throw 'Uninstaller touched user data' }
} finally {
    # A failing run is left for inspection; never recursively remove user data.
    if (-not (Test-Path -LiteralPath $key)) {
        foreach ($path in @($uninstaller, $sentinel)) {
            if (Test-Path -LiteralPath $path) { Remove-Item -LiteralPath $path }
        }
        if (-not (Get-ChildItem -LiteralPath $dest)) { Remove-Item -LiteralPath $dest }
        if (-not (Get-ChildItem -LiteralPath $base)) { Remove-Item -LiteralPath $base }
    }
}
