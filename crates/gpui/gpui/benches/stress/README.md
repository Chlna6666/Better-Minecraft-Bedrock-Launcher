# Native stress measurements

The gallery and automated mode render the same GPUI window. `--scenario=all`
runs each page in turn; `combined` runs the simultaneous workload. `full-list`
constructs every row. Don't substitute the virtual-list page or reduce the load
when comparing builds.

## Windows: distinguish frame submission from display

On a real display, keep the same display mode, visible window, GPU, load and
backend for both binaries. Use a Release build for each. To observe compositor
display changes as well as the framework counters, use PowerShell 7 and the
official Intel [PresentMon console binary](https://github.com/GameTechDev/PresentMon/releases).
The helper neither installs a driver nor changes desktop settings. Give each
benchmark executable a unique name and choose a new output prefix for each run:

```powershell
.\crates\gpui\gpui\benches\stress\measure-windows.ps1 `
  -Benchmark D:\qa\before.exe -PresentMon D:\qa\PresentMon-2.6.1-x64.exe `
  -OutputPrefix D:\qa\before-full-list-1 -Scenario full-list -Backend nova-vulkan `
  -Load 1 -Warmup 3 -Seconds 20
```

* `.json` is the framework report (CPU build stages, dirty-to-submit, available
  GPU timestamps, process working set and private bytes). The GPU main pass
  does not include every GPU operation. Working set and private bytes differ;
  neither is VRAM.
* `.csv` is the PID-filtered raw PresentMon report. `.observer.json` summarizes
  displayed intervals, drops, present-to-display latency and the thread that
  owns the native window. Thread utilization is relative to **one** logical
  CPU; process CPU is in equivalent busy logical CPUs. Missing thread samples
  stay null. ETW display-change and present latency are **not** an optical
  scanout measurement or input-to-photon.
* The observer computes percentiles from the steady interior of the measured
  duration, excluding 0.5 seconds at each edge. It rejects ambiguous swapchains.
  When comparing runs, check the reported adapter, refresh rate, viewport,
  presentation mode, tearing, content counters and sample counts. On Windows
  DXGI backends, AutoVsync need not mean FIFO; the swapchain and ETW reports
  distinguish the two.
* Alternate before and after (e.g. ABBA), exit other load generators, and use
  multiple independent runs. 240 Hz is a 4.167 ms display interval: check tails
  and missed refreshes, not just average submitted FPS.


## Compare local retained updates

Run the same binary with `--scenario=retained-text` or
`--scenario=retained-elements`. At load 1 there are 1,024 mounted cells;
each model update mutates one cell. Add `--retained-reference` to force
a full window redraw with the identical cell payloads and update order.
The lab JSON reports mounted cells and actual element rebuild, layout request,
prepaint and paint callback counts; layout requests are not a count of Taffy
recomputations. The standard 12-page `all` sweep and full-list are unchanged.

The helper's `-Fifo` flag requests a native FIFO explicitly on all backends.
With no flag the original AutoVSync behavior is unchanged. The matching helper
switch for the forced redraw is `-RetainedReference`. Compare actual ETW
present mode and refresh as well as the requested policy.

In automated local update scenarios the live HUD is held static so it
does not mark the whole window's root dirty. Add the helper switch
`-RetainedDirtyHud` (or lab option `--retained-dirty-hud`) to measure a
local change combined with a root-level HUD notification instead.


## High-volume, small-change matrix

The same executable has two additional non-virtual scenarios. They do **not**
enter the original sequential **all** or **combined** workloads.

* **local-matrix** mounts 1,024 real quote rows at ×1 and 4,096 at ×4 across
  four independently scrollable columns. One logical packet changes 1, 4 or
  16 rows. Clustered changes hit adjacent rows of one pane; spread changes
  cover distant cells and multiple panes (when more than one row changes).
* **local-workspace** adds a synthetic 128-sample plot and moving crosshair,
  independent watch / bid / ask / tape panes, adjacent reordering and a
  replacement quote. Swapping with a reserve changes the row identity at the
  actual view boundary without reducing the number of mounted rows. There is
  no network I/O, real instrument data, or trading.

Select `--local-mutation=same-width|width|color|geometry|animation|mixed`,
`--local-targets=1|4|16`, `--local-pattern=cluster|spread`, and
`--local-context=stable|scroll|width|mixed`. Width context resizes the actual
inner panels rather than the OS window while sampling. Animation moves an
indicator on the same row for a full deterministic cycle before moving to a
different target. `--retained-dirty-hud` adds concurrent HUD invalidation.

`--local-rate=0` (default) advances one packet per workload draw. To
compare supplied throughput under overload, use e.g.
`--local-rate=480 --local-burst=8`: a monotonic clock determines when packets
would arrive; each wake has a bounded service quota, and excess packets remain
in a counted backlog. Both modes use the same packet sequence and seed.
Use --local-labels=novel for fresh deterministic prices with many glyph-run combinations; the matrices can also use repeated labels to isolate layout and paint. The JSON reports offered, processed, pending, and logical enqueue-to-process
latency. These are synthetic, **not** a real feed, an input-to-display
measurement, or a count of displayed events. Multiple processed packets can
be coalesced into one visible state. Use `--local-seed=N` to rerun a sequence.

Use `--retained-reference` for an equally loaded forced redraw.
With fixed frame count you can compare the final model digest; for exact
same-window ordered painter-operation comparison use the separate diagnostic
mode `--verify-local --auto --frames=40 --warmup=4`. This makes an extra
full draw with the same data and compares it with the retained scene,
including paint order, glyphs, clipping and animation values. The extra
draw excludes the mode from timing. Counts are real row lifecycle callbacks,
not all record visits, Taffy operations or GPU redraw work.

## Blur coverage and radius sweep

`--scenario=local-blur` uses the same benchmark window and reports renderer
source/target pixel work, pyramid levels, relevant pass counts, upload
bytes, CPU/owner timings and working set. `--blur-coverage=small|panel|titlebar|full`
tests approximately 230×140, 560×340, a 42-pixel title strip, or all of the
workload canvas; exact clipped logical dimensions are recorded. Pick
`--blur-sigma=0|0.1|2|4|10|20|24`, `--blur-kind=backdrop|filter` and
`--blur-damage=inside|outside`. The 560×340/σ24 spot mirrors the footprint
and radius of the existing GPUI visual lab; scene contents are different.
Outside damage is not meaningful for full coverage. Nova legacy backdrop-named source/target counters include shared blur work (including content filters) and are not filter-specific timings. “GPU main pass” means the existing
main-pass timer, not blur-only GPU execution.

Example using the existing Windows ETW observer:
```powershell
./measure-windows.ps1 -Benchmark ./gpui-stress.exe -PresentMon ./PresentMon.exe `
  -OutputPrefix ./matrix -Scenario local-matrix -Fifo -Load 4 `
  -LabOptions @('--local-mutation=mixed','--local-targets=16','--local-pattern=spread','--local-context=mixed')
```



Focused repeatable combinations (unspecified options keep the defaults):

| Scenario | Workload | Scale |
|---|---|---:|
| local-matrix | same-width; one row; a stable parent | 1, 4 |
| local-matrix | width; four neighboring rows | 1 |
| local-matrix | color; 16 spread across sibling panels | 1 |
| local-matrix | geometry; four spread; concurrent scroll | 1 |
| local-matrix | animation; one row held through one cycle | 1 |
| local-matrix | mixed; 16 neighboring rows; parent-width changes | 1 |
| local-matrix | mixed; 16 spread; width and scroll | 4 |
| local-workspace | mixed; four spread; width and scroll; novel prices | 1, 4 |
| local-workspace | mixed; 16 spread and novel prices; 480 packets/s; burst 8 | 1, 4 |

For each case compare default retained with `-RetainedReference` on the
same binary, and reverse order on repeats. Check both the common-case
and tail latency; scroll or panel-width changes can invalidate many
otherwise untouched rows. A paced test's warmup debt is separately
reported, since it can survive until the trial ends.



## Real animated blur, with independent sources and depth

The `blur-motion` page is separate from the earlier stationary
`local-blur` sweep. It creates background and foreground canvases in distinct
painter positions and one or four individually clipped moving backdrop panes.
Every model tick has a reproducible phase; replay does not use a wall-clock
easing library. Choose:

- `--motion-panes=1|4`
- `--motion-stacking=disjoint|overlap` (four-pane test)
- `--motion-where=back|front|panes|back-front|all`
- `--motion-size=compact|standard` (218×150 or 332×218 logical pixels)
- `--motion-sigma=0.1..32.0`

Keep pane size, sigma, pane count, and load fixed when comparing overlap,
back-vs-front activity, or retained-vs-forced. At load 1 the picture has 112
background and 28 foreground shapes; at load 4 both counts quadruple.
Overlap is measured, not assumed: the JSON records clipped area,
pair intersections, and depth inside the inset rounded panes. The historical
filter counters include shared blur stages. Positive-radius frames with no
new Gaussian target work are reported separately, not called a universal
cache hit. GPU timing is the measured main pass, not total GPU work or
Gaussian-only duration.

```powershell
./measure-windows.ps1 -Benchmark ./gpui-stress.exe -PresentMon ./PresentMon.exe `
  -OutputPrefix ./layered -Scenario blur-motion -Fifo `
  -LabOptions @('--motion-panes=4','--motion-where=all','--motion-stacking=overlap')
```

Add `--verify-local --auto --frames=66 --warmup=4` directly to the program
for a separate Scene-order/clip comparison against a full UI draw.
The verifier itself is never part of a timing run.

## Stable terminal numbers and native geometry

`local-terminal` uses the same synthetic feed as `local-workspace` but
defaults to anchored numbers, tabular digits, clipped/ellipsized fixed columns,
independent scroll bodies and headers that stay outside the scrolling body.
`--local-columns=reflow-stress` keeps the historical sizing stress. The
historical page and the original legacy scenarios are unchanged by default.
Normal stable rows are 18 px high; the older fixture is 14 px tall.
Do not attribute FPS differences between the different layouts to a
same-geometry optimization. Compare the same stable layout against
`--retained-reference` for a fair rendering A/B.

Use `--local-geometry-check=on` for actual prepaint/header and scroll-geometry
probes in a non-timed run. Use e.g. `--viewport=1000x720` or
`--viewport=1420x850` with `--local-mutation=width --local-labels=novel` to
exercise negative numbers and genuine overflow without nudging sibling columns.
`--local-mutation=mixed --local-context=mixed` separately gives intended
row-height changes, pane resizing and scrolling rather than accidental shifts.


### Single-parent sibling lifecycle

This is an additional page in the same native stress program. It does not
replace any of the original 12 scenarios or change the "all" sequence:

    cargo run --release -p gpui-stress -- --auto --fifo --scenario=local-siblings --load=4 --siblings-operation=mixed --siblings-count=16 --siblings-pattern=spread
    cargo run --release -p gpui-stress -- --auto --fifo --scenario=local-siblings --load=4 --siblings-operation=mixed --siblings-count=16 --siblings-pattern=spread --verify-local --warmup=5 --frames=20

The parent owns 1,024 × load real sibling Views; no virtual rows or visibility
pruning at construction. Options select 1, 4 or 16 targeted siblings in a
cluster or spread across the parent. "patch" edits row visuals, "bounds" changes
actual row height, "replace" allocates a new identity at the same position,
"remove-insert" detaches real rows for one update then reinserts their original
identities, and "reorder" swaps the targeted children with disjoint partners.
"mixed" cycles through them. A reorder of N pairs affects 2N placements.

"sibling_work" separates parent render calls from child Render/RequestLayout/
Prepaint/Paint callbacks. It records actual min/max attached rows, each mutation
class and a model digest. "retained-reference" forces the original full
redraw with the same fixture. "verify-local" additionally compares the
committed Scene with the full Scene in the same window after each mutation;
it is a correctness mode and its callback totals include forced draws.


For a separate diagnosis run, set BMCBL_GPUI_SPLICE_WORK=1 to log how many
clean leaves and actual prepaint spans GPUI adopts, or BMCBL_GPUI_ELEMENT_WORK=1
for phase self-times. Leave both off for actual A/B timing: the probes add work
and stdout/console scheduling that can distort latency.


### Parent and child changing in the same frame

Add one of these flags to the existing `local-siblings` scenario:

- `--siblings-parent-update=paint`: toggle a parent-owned absolute stripe and mutate
  the selected children in the same step. The stripe is outside row layout.
- `--siblings-parent-update=resize`: additionally alternate the parent width
  between 100% and 96%, without changing the viewport or filtering any rows.

Combine with `patch` to isolate parent plus same-size child changes and with
`mixed` to include replacement, removal/insertion, reorder, and height changes.
Default `none` does not change any existing case. Under `--verify-local`, compare
both parent and child changes against a full rebuild before collecting A/B
latencies with the Windows FIFO helper. A frame that changes constraints is
allowed to remeasure and place children.

### Large non-virtual sibling tree

`--scenario=local-siblings --load=4 --siblings-rows=16700 --siblings-count=16 --siblings-pattern=spread`
changes the number of real sibling views without changing the default workload. Each row has
multiple native layout nodes. The JSON separates attached row count, resident native tree node
count, per-frame layout requests, and Scene primitives; a clipped row need not produce a visible
primitive. Start with the normal and intermediate sizes before trying 100000 actual rows.
Use `--siblings-operation=replace`, `remove-insert`, `reorder` or `mixed` to keep the structural
workload, and `--siblings-parent-update=width-sweep` to add a real parent width mutation.

Use `--siblings-notify=regional` to send row model changes through the exact
committed owner plus its clipped damage region, rather than a plain entity
Notify. The default route and row/scene workload are unchanged. In this mode
`region_deliveries` records [owners notified this way, entity Notify fallbacks]
since the end of warmup. `region_dispatch_us` records [total, maximum individual]
notification wall time, separate from CPU frame construction. Parent structural
notifications are unchanged.

For alternating remove/insert Scene checks, choose an odd cadence such as --verify-local-every=7; even cadences can inspect only one phase.
