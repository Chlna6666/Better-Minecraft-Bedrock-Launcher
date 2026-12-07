
param(
    [Parameter(Mandatory)][string]$Adb,
    [Parameter(Mandatory)][string]$Serial,
    [Parameter(Mandatory)][string]$OutputDir,
    [ValidateRange(3,20)][int]$Iterations=6,
    [int]$HomeX=658, [int]$TasksX=871, [int]$NavY=44,
    [switch]$SettingsScroll,
    [switch]$TwoFingerScroll,
    [int]$SettingsX=940, [int]$SettingsTabX=115, [int]$SettingsTabY=170, [int]$ScrollX=850,
    [int]$ScrollTopY=410, [int]$ScrollBottomY=740
)
$ErrorActionPreference='Stop'
$pkg='org.bmcbl.android.smoke'
$display=$null
$found=$false
foreach($line in (& $Adb -s $Serial shell dumpsys activity activities)) {
    if($line -match 'Display #(\d+) \(activities'){$display=[int]$Matches[1]}
    if($line -match 'topResumedActivity=.*org\.bmcbl\.android\.smoke/'){
        $found=$true
        break
    }
}
if(!$found -or $null -eq $display) { throw "Open the BMCBL smoke package and finish the test onboarding before measurement." }
$layer=$null
foreach($line in (& $Adb -s $Serial shell dumpsys SurfaceFlinger --list)) {
    if($line -match '^RequestedLayerState\{(.+?\sSurfaceView\[org\.bmcbl\.android\.smoke/[^]]+\]\(BLAST\)#\d+) parentId='){
        $layer=$Matches[1]
        break
    }
}
if(!$layer -or $layer.Contains("'")) { throw "The smoke GPUI BLAST SurfaceView layer is unavailable." }
function Read-Presents {
    $data=@(& $Adb -s $Serial shell "dumpsys SurfaceFlinger --latency '$layer'")
    if($LASTEXITCODE -ne 0 -or !$data -or $data[0] -notmatch '^\d+$') { throw "Could not read compositor timings." }
    $period=[long]$data[0]
    $timestamps=@(foreach($line in ($data | Select-Object -Skip 1)) {
        if($line -match '^\d+\s+(\d+)\s+\d+\s*$'){
            $value=[long]$Matches[1]; if($value -gt 0 -and $value -lt [long]::MaxValue){$value}
        }
    })
    [pscustomobject]@{Period=$period; Values=@($timestamps | Sort-Object -Unique)}
}
function Tap([int]$x,[int]$y=$NavY) {
    & $Adb -s $Serial shell input -d $display tap $x $y
    if($LASTEXITCODE -ne 0){throw "Navigation tap failed."}
}
function Scroll([int]$fromY,[int]$toY) {
    if($TwoFingerScroll){
        $result=& $Adb -s $Serial shell "CLASSPATH=/data/local/tmp/bmcbl-touch-benchmark.dex app_process /system/bin BmcblTouchBench $display 2 $ScrollX $fromY $toY"
        if($LASTEXITCODE -ne 0 -or $result -notmatch '^contacts=2 moves=36 '){throw "Two-finger scroll fixture failed."}
        $script:touchDispatch.Add($result)
        return
    }
    & $Adb -s $Serial shell input -d $display swipe $ScrollX $fromY $ScrollX $toY 450
    if($LASTEXITCODE -ne 0){throw "Settings swipe failed."}
}
function Measure-Burst([string]$scenario,[int]$iterate,[scriptblock]$action,[int]$settleMs=620) {
    $before=Read-Presents
    if($before.Values.Count -eq 0){throw "No baseline frames from the application surface."}
    $latest=$before.Values[-1]
    if($action){& $action}
    Start-Sleep -Milliseconds $settleMs
    $after=Read-Presents
    if($after.Period -ne $before.Period){throw "Display refresh period changed."}
    $new=@($after.Values | Where-Object {$_ -gt $latest})
    if($new.Count -eq 0 -and $action){Write-Warning "No fresh presented frame for $scenario #$iterate"}
    for($j=0;$j -lt $new.Count;$j++){
        [pscustomobject]@{
            scenario=$scenario; run=$iterate; frame=$j+1
            period_ns=$after.Period; present_ns=$new[$j]
            gap_ns=if($j -gt 0){$new[$j]-$new[$j-1]}else{$null}
        }
    }
}
$null=New-Item -ItemType Directory -Force -Path $OutputDir
$touchDispatch=[System.Collections.Generic.List[string]]::new()
if($TwoFingerScroll){$SettingsScroll=$true}
Tap $HomeX
Start-Sleep -Milliseconds 750
Tap $TasksX
Start-Sleep -Milliseconds 750
Tap $HomeX
Start-Sleep -Milliseconds 750
$rows=@(Measure-Burst 'idle_home' 1
    for($i=1;$i -le $Iterations;$i++){
       Measure-Burst 'home_to_tasks' $i { Tap $TasksX }
       Start-Sleep -Milliseconds 250
       Measure-Burst 'tasks_to_home' $i { Tap $HomeX }
       Start-Sleep -Milliseconds 250
    }
    if($SettingsScroll) {
        Tap $SettingsX
        Start-Sleep -Milliseconds 750
        Tap $SettingsTabX $SettingsTabY
        Start-Sleep -Milliseconds 420
        Scroll $ScrollBottomY $ScrollTopY
        Start-Sleep -Milliseconds 420
        Scroll $ScrollTopY $ScrollBottomY
        Start-Sleep -Milliseconds 420
        for($i=1;$i -le $Iterations;$i++) {
            Measure-Burst 'settings_scroll_down' $i { Scroll $ScrollBottomY $ScrollTopY } 320
            Start-Sleep -Milliseconds 180
            Measure-Burst 'settings_scroll_up' $i { Scroll $ScrollTopY $ScrollBottomY } 320
            Start-Sleep -Milliseconds 180
        }
    }
)
if($rows.Count -eq 0){throw "There were no presented frames in the measured workload."}
$path=Join-Path $OutputDir 'android-animation-frames.csv'
$rows | Export-Csv -Path $path -NoTypeInformation -Encoding utf8
if($TwoFingerScroll){
    $touchDispatch | Select-Object -Skip 2 | Set-Content -LiteralPath (Join-Path $OutputDir 'android-touch-dispatch.txt')
}
$rows | Group-Object scenario | ForEach-Object {
    $gaps=@($_.Group | ForEach-Object {$_.gap_ns} | Where-Object {$_ -ne $null} | Sort-Object)
    $p50=if($gaps.Count){[Math]::Round($gaps[[Math]::Ceiling($gaps.Count*.50)-1]/1e6,2)}
    $p95=if($gaps.Count){[Math]::Round($gaps[[Math]::Ceiling($gaps.Count*.95)-1]/1e6,2)}
    $p99=if($gaps.Count){[Math]::Round($gaps[[Math]::Ceiling($gaps.Count*.99)-1]/1e6,2)}
    $max=if($gaps.Count){[Math]::Round($gaps[-1]/1e6,2)}
    $period=$_.Group[0].period_ns
    [pscustomobject]@{
        scenario=$_.Name; samples=$_.Count; runs=@($_.Group.run|Sort-Object -Unique).Count
        intervals=$gaps.Count; p50_ms=$p50; p95_ms=$p95; p99_ms=$p99; max_ms=$max
        gaps_over_one_vsync=@($gaps|Where-Object {$_ -gt (1.5*$period)}).Count
        refresh_hz=[Math]::Round(1e9/$period)
    }
} | Export-Csv -Path (Join-Path $OutputDir 'android-animation-summary.csv') -NoTypeInformation -Encoding utf8
Get-Content (Join-Path $OutputDir 'android-animation-summary.csv')
