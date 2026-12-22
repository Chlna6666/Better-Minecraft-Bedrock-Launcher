# Record just one native stress process. No input injection,
# display-mode change, performance-plan change or driver installation is needed.
# Supply the Intel PresentMon 2.x console binary (not its overlay installer).
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Benchmark,
    [Parameter(Mandatory)][string]$PresentMon,
    [Parameter(Mandatory)][string]$OutputPrefix,
    [Parameter(Mandatory)][string]$Scenario,
    [ValidateSet(1,2,4)][int]$Load = 1,
    [ValidateRange(4,3600)][int]$Seconds = 8,
    [ValidateRange(1,60)][int]$Warmup = 2,
    [string]$Backend = 'nova-vulkan',
    [switch]$Fifo,
    [switch]$RetainedReference,
    [switch]$RetainedDirtyHud,
    [string[]]$LabOptions = @()
)
$ErrorActionPreference = 'Stop'
$exe = Get-Item -LiteralPath $Benchmark
$pm = Get-Item -LiteralPath $PresentMon
$prefix = [IO.Path]::GetFullPath($OutputPrefix)
if (!(Test-Path -LiteralPath (Split-Path $prefix))) { throw 'Output directory must already exist.' }
foreach ($suffix in '.json','.csv','.observer.json','.log','.err','.pm.log','.pm.err') {
    if (Test-Path -LiteralPath ($prefix + $suffix)) { throw "Output already exists: $prefix$suffix" }
}
if (Get-Process -Name $exe.BaseName -ErrorAction SilentlyContinue) {
    throw 'Another process has the same executable name; give the benchmark copy a unique name.'
}
if (-not ('Gpui.StressWindow' -as [type])) {
    Add-Type -TypeDefinition @'
namespace Gpui {
    public static class StressWindow {
        [System.Runtime.InteropServices.DllImport("user32.dll")]
        public static extern uint GetWindowThreadProcessId(System.IntPtr hwnd, out uint processId);
    }
}
'@
}
function Percentile($sorted, [double]$fraction) {
    if ($sorted.Count) { $sorted[[math]::Max(0, [math]::Ceiling($sorted.Count * $fraction) - 1)] }
}
function Summarize($values) {
    $s = @($values | Sort-Object)
    [ordered]@{ n = $s.Count; p50 = Percentile $s .5; p95 = Percentile $s .95; p99 = Percentile $s .99 }
}
$argsForLab = @('--auto',"--backend=$Backend","--scenario=$Scenario","--load=$Load","--seconds=$Seconds","--warmup-seconds=$Warmup",('"--output='+$prefix+'.json"'))
if ($Fifo) { $argsForLab += '--fifo' }
if ($RetainedReference) { $argsForLab += '--retained-reference' }
if ($RetainedDirtyHud) { $argsForLab += '--retained-dirty-hud' }
foreach ($option in $LabOptions) {
    if ($option -cnotmatch '^--(?:local-(?:mutation|targets|pattern|context|rate|burst|seed|labels|columns|geometry-check)|siblings-(?:operation|count|pattern|parent-update|text|rows|notify)|viewport|blur-(?:sigma|coverage|kind|damage)|motion-(?:panes|stacking|where|size|sigma))=[a-zA-Z0-9.-]+$') {
        throw "Unsupported lab option: $option"
    }
    $argsForLab += $option
}
$traceName = 'gpui-stress-' + [guid]::NewGuid().ToString('N')
$traceArgs = @('--process_name', ('"' + $exe.Name + '"'), '--output_file', ('"' + $prefix + '.csv"'),
    '--no_console_stats','--v1_metrics','--qpc_time','--session_name',$traceName,
    '--terminate_on_proc_exit','--timed',($Warmup+$Seconds+35),'--terminate_after_timed')
$trace = Start-Process -FilePath $pm.FullName -ArgumentList $traceArgs -PassThru -WindowStyle Hidden -RedirectStandardError ($prefix+'.pm.err') -RedirectStandardOutput ($prefix+'.pm.log')
Start-Sleep -Milliseconds 400
# The native display window must be visible for physical presentation.
$app = Start-Process -FilePath $exe.FullName -ArgumentList $argsForLab -PassThru -NoNewWindow -RedirectStandardError ($prefix+'.err') -RedirectStandardOutput ($prefix+'.log')
$samples = [Collections.Generic.List[object]]::new()
$timeout = [Diagnostics.Stopwatch]::StartNew()
while (!$app.HasExited) {
    if ($timeout.Elapsed.TotalSeconds -gt $Warmup + $Seconds + 60) {
        # Only our own synthetic benchmark; never close a launcher/game/user window.
        [void]$app.CloseMainWindow()
        if (!$app.WaitForExit(2500)) { $app.Kill() }
        throw 'Benchmark did not finish in its allotted time.'
    }
    $app.Refresh()
    if ($app.MainWindowHandle -ne [IntPtr]::Zero) {
        [uint32]$owner = 0
        $threadID = [Gpui.StressWindow]::GetWindowThreadProcessId($app.MainWindowHandle,[ref]$owner)
        if ($owner -eq $app.Id) {
            try {
                $thread = $app.Threads | Where-Object Id -eq $threadID | Select-Object -First 1
                if ($thread) {
                    $samples.Add([pscustomobject]@{qpc=[Diagnostics.Stopwatch]::GetTimestamp(); tid=$threadID;
                        thread_ms=$thread.TotalProcessorTime.TotalMilliseconds;
                        process_ms=$app.TotalProcessorTime.TotalMilliseconds;
                        working_set=$app.WorkingSet64; private_bytes=$app.PrivateMemorySize64})
                }
            } catch {
                # The process can exit between enumerating its threads and reading
                # a thread's accounting. Don't hide errors while it is still live.
                if (!$app.HasExited) { throw }
            }
        }
    }
    [void]$app.WaitForExit(250)
}
$app.WaitForExit()
if (!$trace.WaitForExit(700)) {
    # Name-filtered PresentMon may wait for another process of the same name.
    # Flush only this helper's uniquely named ETW session; don't terminate its
    # recorder process or disturb any other PresentMon client.
    & $pm.FullName --session_name $traceName --terminate_existing_session *> $null
    if (!$trace.WaitForExit(40000)) { throw "Trace did not finish; its bounded capture will stop automatically." }
}
if ($app.ExitCode -ne 0) { throw "Benchmark failed ($($app.ExitCode)); inspect $prefix.err." }
if ($trace.ExitCode -ne 0 -or !(Test-Path ($prefix+'.csv'))) { throw "PresentMon failed; inspect $prefix.pm.err." }
$page = (Get-Content -LiteralPath ($prefix+'.json') -Raw | ConvertFrom-Json).pages[0]
if ($page.invalid -or $page.page -ne $Scenario -or $page.conditions.load -ne $Load) { throw 'Benchmark invalid or workload mismatch.' }
$frames = @(Import-Csv -LiteralPath ($prefix+'.csv') | Where-Object { [int]$_.ProcessID -eq $app.Id })
if (!$frames.Count) { throw 'No ETW frames for this benchmark PID.' }
$chains = @($frames|Group-Object SwapChainAddress|Sort-Object Count -Descending)
if ($chains.Count -gt 1 -and $chains[1].Count -gt $chains[0].Count / 10) { throw 'Multiple material swapchains; inspect the trace instead of combining them.' }
$frames = $chains[0].Group
$hz = [Diagnostics.Stopwatch]::Frequency
# The ETW run also sees startup/warmup. Analyse a steady interior interval from
# the final present, omitting 0.5 s at each edge. It is NOT click-to-photon.
$end = [long]$frames[-1].QPCTime
$lower = $end - [long](($page.elapsed_ms / 1000.0 - .5)*$hz)
$upper = $end - [long](.5*$hz)
$steady = @($frames|Where-Object {[long]$_.QPCTime -ge $lower -and [long]$_.QPCTime -le $upper})
# Displayed FPS is the number of observed new frames in the fixed measurement
# interval, not the local pace of whatever subset of presents was displayed.
# Use the actual display timestamp; a present can cross either edge.
$displayed = @($frames | Where-Object {
    if ($_.Dropped -eq '0' -and [double]$_.msBetweenDisplayChange -gt 0) {
        $at = [long]$_.QPCTime + [double]$_.msUntilDisplayed * $hz / 1000.0
        $at -ge $lower -and $at -lt $upper
    }
})
$displaySeconds = ($upper - $lower) / $hz
$threads = @($samples | Where-Object { $_.qpc -ge $lower -and $_.qpc -le $upper })
$uiPercent = $null; $processCpuCores = $null
if ($threads.Count -gt 1 -and $threads[0].tid -eq $threads[-1].tid) {
    $dt = ($threads[-1].qpc-$threads[0].qpc) * 1000.0 / $hz
    $uiPercent = [math]::Round(($threads[-1].thread_ms-$threads[0].thread_ms)*100/$dt,2)
    $processCpuCores = [math]::Round(($threads[-1].process_ms-$threads[0].process_ms)/$dt,3)
}
$intervals = @($displayed|ForEach-Object {[double]$_.msBetweenDisplayChange})
$displaySpan = if ($displayed.Count -gt 1) {
    $displayTimes = $displayed | ForEach-Object {
        [long]$_.QPCTime + [double]$_.msUntilDisplayed * $hz / 1000.0
    } | Measure-Object -Minimum -Maximum
    ($displayTimes.Maximum - $displayTimes.Minimum) / $hz
}
$observed = [ordered]@{
    scenario=$Scenario; backend=$page.conditions.backend; adapter=$page.conditions.adapter; mode=$page.conditions.mode;
    executable_sha256=(Get-FileHash -LiteralPath $exe.FullName).Hash; load=$Load; viewport=$page.conditions.viewport;
    logical_cpus=[Environment]::ProcessorCount;
    refresh_ns=$page.conditions.refresh_ns; etw_present_modes=@($steady.PresentMode|Sort-Object -Unique);
    sync_intervals=@($steady.SyncInterval|Sort-Object -Unique); allows_tearing=@($steady.AllowsTearing|Sort-Object -Unique);
    present_count=$steady.Count; displayed_count=$displayed.Count; dropped_count=@($steady|Where-Object Dropped -eq '1').Count;
    displayed_fps=$(if($displayed.Count -gt 0 -and $displaySeconds -gt 0){[math]::Round($displayed.Count/$displaySeconds,2)});
    display_measurement_seconds=$displaySeconds; display_observed_span_seconds=$displaySpan;
    unobserved_refresh_slots=$(if($displayed.Count -gt 0 -and $displaySeconds -gt 0 -and ($page.conditions.refresh_ns -gt 0)) {
        [math]::Max(0, [math]::Round($displaySeconds * 1e9 / $page.conditions.refresh_ns) - $displayed.Count)
    });
    display_interval_ms=(Summarize $intervals);
    present_to_display_ms=(Summarize @($displayed|ForEach-Object {[double]$_.msUntilDisplayed}));
    ui_thread_one_core_percent=$uiPercent; process_equivalent_cores=$processCpuCores; cpu_samples=$threads.Count;
    note='Displayed FPS counts ETW-confirmed frames in a fixed interval, null when none are confirmed. Unobserved refresh slots are not PresentMon Dropped events. Present-to-display is not input-to-photon. Benchmark working set/private bytes are not VRAM.'
}
$observed|ConvertTo-Json -Depth 5|Set-Content -LiteralPath ($prefix+'.observer.json') -Encoding utf8
$observed|ConvertTo-Json -Depth 5 -Compress
