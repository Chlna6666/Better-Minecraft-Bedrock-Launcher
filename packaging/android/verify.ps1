param(
    [Parameter(Mandatory)][string]$Adb,
    [Parameter(Mandatory)][string]$Serial,
    [ValidatePattern('^\d*$')][string]$DisplayId = '',
    [string]$Apk = (Join-Path $PSScriptRoot '..\..\target\android-preview\BMCBL-android-preview-x86_64.apk')
)
#Requires -Version 7.4
$ErrorActionPreference='Stop'
$adbExe = (Resolve-Path -LiteralPath $Adb).Path
$apkPath = (Resolve-Path -LiteralPath $Apk).Path
$output = Split-Path -Parent $apkPath
$package = 'org.bmcbl.android'
function Device([string[]]$Arguments) {
    & $adbExe -s $Serial @Arguments
    if ($LASTEXITCODE -ne 0) { throw "ADB command failed: $($Arguments -join ' ')" }
}
if ((Device @('get-state')).Trim() -ne 'device') { throw "Connect $Serial with adb before running the smoke test." }
if (((Device @('install','-r',$apkPath)) -join [Environment]::NewLine) -notmatch 'Success') { throw 'APK install did not report success.' }
function Find-AppDisplay {
    $activity = (Device @('shell','dumpsys','activity','activities')) -join "`n"
    $logical = $null
    $foreground = $false
    foreach ($line in $activity -split "`n") {
        if ($line -match '^Display #(\d+) ') { $logical = $Matches[1] }
        if ($null -ne $logical -and $line -match 'topResumedActivity=.*org\.bmcbl\.android/\.PreviewActivity') { $foreground = $true; break }
    }
    if (!$foreground) { throw 'Cannot find the active preview display.' }
    $displays = (Device @('shell','dumpsys','display')) -join "`n"
    if ($displays -match "displayId=$logical, uniqueId='local:(\d+)'") { return $Matches[1] }
    throw "Cannot map preview display $logical to a physical display; specify -DisplayId."
}
$failed=@()
foreach ($backend in @('gles','vulkan')) {
    $backendId = if ($backend -eq 'gles') { 0 } else { 1 }
    Device @('shell','am','start','-S','-W','-n',"$package/.PreviewActivity",'--es','backend',$backend)
    $appPid = (Device @('shell','pidof','-s',$package)).Trim()
    if ($appPid -notmatch '^\d+$') { throw 'Preview process not running.' }
    $logs = @()
    $deadline = [DateTime]::UtcNow.AddSeconds(18)
    do {
        $logs = @(Device @('logcat','-d',"--pid=$appPid",'-s','BMCBLAndroid:I'))
        if (($logs -join "`n") -match "presented backend=$backendId |E BMCBLAndroid") { break }
        Start-Sleep -Milliseconds 400
    } until ([DateTime]::UtcNow -ge $deadline)
    $logs | Set-Content -LiteralPath (Join-Path $output "$backend.log") -Encoding utf8
    $logs | Out-Host
    $capture = @('-s',$Serial,'exec-out','screencap','-p')
    $capture += @('-d',$(if ($DisplayId) { $DisplayId } else { Find-AppDisplay }))
    $screenshot = Join-Path $output "$backend.png"
    & $adbExe @capture > $screenshot
    if ($LASTEXITCODE) { throw "Unable to capture $backend." }
    $png = [IO.File]::ReadAllBytes($screenshot)
    if ($png.Length -lt 8 -or [BitConverter]::ToString($png,0,8) -ne '89-50-4E-47-0D-0A-1A-0A') {
        throw "Invalid screenshot for $backend; specify the physical -DisplayId."
    }
    if (($logs -join "`n") -notmatch "presented backend=$backendId ") { $failed += $backend }
}
if ($failed.Count) { throw ('No successful present logged for: ' + ($failed -join ', ')) }
