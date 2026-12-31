# Architecture

This document describes the stable layering, crate responsibilities and dependency direction of the
BMCBL workspace. Code and rustdoc are authoritative for implementation details; cross-layer changes
must update this document or add an ADR.

## 1. Layers

```mermaid
flowchart TB
    subgraph App["Application"]
        UI["src/ui - GPUI pages, components, windows, map viewer"]
        Core["src/core - Minecraft, versions, resources, networking"]
        Downloads["src/downloads - downloads and verification"]
        Config["src/config - configuration and migration"]
        Plugins["src/plugins - WASM plugin host"]
    end
    subgraph Framework["Application framework"]
        Egpui["egpui - lifecycle, runtime, services, UI bridge"]
        EgpuiBuild["egpui-build / egpui-manifest"]
    end
    subgraph UiCore["UI core"]
        Gpui["gpui - windows, entities, elements, layout, scene, presentation"]
        Gpui3d["gpui_3d - 3D scene preparation and extension"]
    end
    subgraph Gfx["Graphics"]
        Nova["nova-gfx - gfx-core plus backends"]
    end
    subgraph Domain["Domain and storage"]
        Bedrock["bedrock-world / bedrock-leveldb / bedrock-map-render / bedrock-scene and related crates"]
    end
    UI --> Core
    UI --> Bedrock
    UI --> Config
    UI --> Plugins
    Core --> Downloads
    UI --> Gpui
    UI --> Egpui
    Egpui --> Gpui
    Gpui --> Nova
    Gpui3d --> Gpui
    Gpui3d --> Nova
    Core --> Bedrock
```

## 2. Dependency direction (hard rules)

```text
BMCBL app (src/)
  -> egpui, gpui_platform, gpui, gpui_3d, gfx-core, bedrock-*, bmcbl-plugin-runtime
egpui -> gpui_platform + gpui
gpui_3d -> gpui + gfx-core
gpui -> gfx-core + selected gfx-<backend>
gpui_platform -> gpui + target(gpui_windows | gpui_linux | gpui_macos)
gpui_windows / gpui_linux / gpui_macos -> gpui
bedrock-scene -> bedrock-world + bedrock-block-model + bedrock-map-render + gpui_3d (without gpui-sidecar)
gfx-<backend> -> gfx-core (+ gfx-memory / gfx-shader)
```

- **No reverse dependencies.** `nova-gfx`/`gfx-*` must not depend on `gpui`, `egpui`, the
  application or any UI concept. `gpui` must not depend on BMCBL application code.
- **Windowing stays at the edge.** `gfx-core` has no `winit`/`raw-window-handle` dependency;
  each backend defines native targets through `SurfaceDevice::SurfaceTarget`.
- **The framework owns no product logic.** `egpui` provides lifecycle, runtime, UI bridges, i18n,
  desktop tray/notifications/single-instance services, and durable-task abstractions; downloads, worlds and maps remain in `src/`.
- **Domain crates stay free of UI/GPU policy.** `bedrock-*` handles Bedrock data and CPU
  rendering without depending on `gpui`.
- **Bedrock scene construction belongs to the domain layer.** `bedrock-scene` converts decoded
  chunks and structures into material-tagged faces, meshes and voxel descriptions. Boundary
  snapshots support incremental builds across chunk edges. The crate reuses the map palette
  and the standalone engine's CPU-side data types. Callers own world I/O, visibility scheduling,
  texture uploads and GPU submission.
- **World semantics and database mechanics stay separate.** `bedrock-world` is the reusable
  semantic layer for parsing, querying, and editing typed world data, including `level.dat`,
  players, chunks, blocks, biomes, entities, and map items. It accesses records through
  `WorldStorage`, with transactions validating and committing writes; callers do not need a
  LevelDB handle and can use in-memory or other storage implementations. New world domains such as
  events or game ticks belong in their corresponding `bedrock-world` modules. `bedrock-leveldb`
  owns raw key/value database and file mechanics only, not map semantics.
- **NBT codecs are independent.** `bedrock-nbt` owns NBT/SNBT values, binary encoding and
  text parsing without depending on worlds, storage or UI. `bedrock-world` depends on it
  and retains `level.dat` headers, historical version semantics and world validation.
  Applications can use `bedrock-nbt` directly.

These constraints define the gpui / nova-gfx boundary; cross-layer changes must update
this document.

### 2.1 3D engine and UI Sidecar

The 3D producer path belongs to gpui_3d and nova-gfx; GPUI consumes the resulting texture and
handles window presentation. The GPUI adapter is optional behind the gpui-sidecar Cargo feature;
BMCBL must enable it explicitly. Ordinary Sidecars use the same ordered graphics queue for production
and consumption by default. Use a separate physical queue only when native GPU timestamps show a
benefit, while retaining nova-gfx's general IndependentGraphicsIfAvailable capability.

Retire in-flight resources only after the relevant submission or fence has actually completed.
Keep host timings separate from native GPU timestamps, and do not add CPU fence waits to the hot
path. Performance work must preserve rendering quality and valid passes; it must not trade them for
lower frame rates or per-frame CPU synchronization. Multi-SceneView, resize, suspend/resume, device
loss and in-flight resource reuse need failure paths.

## 3. Crate responsibilities

| Crate | Responsibility | Constraint |
| --- | --- | --- |
| `gpui` | Windows, entity state, declarative elements, layout, input, text, scene, presentation | Generic UI core; no BMCBL business logic |
| `gpui_platform` | Native application composition | Selects the desktop provider and injects it into GPUI |
| `gpui_windows` | Win32 windows, input, DirectWrite and display clock | Owns Win32 resources and supplies native frame wakes |
| `gpui_linux` | Wayland, X11 and headless event loops, windows and XDG desktop settings | Owns Wayland and X11 event loops |
| `gpui_macos` | AppKit windows, input, CoreVideo and libdispatch | Owns AppKit and connects the Metal layer to presentation |
| `gpui_3d` | 3D scenes, cameras, materials, animation, queries, glTF, offscreen and scene views | Scene preparation and extension resources only; presentation belongs to gpui/nova |
| `gpui_tokio` | GPUI/Tokio task integration | No runtime handles in UI state |
| `gpui_hooks` / `gpui_hooks_macros` | Hooks and their macros | UI state reuse only |
| `gpui_macros` | Procedural-macro mirror for GPUI | Keep behaviour aligned with upstream macros |
| `lucide_gpui` | Lucide icon assets for GPUI | Icons generated at build time |
| `egpui` | Desktop host, Tokio/Rayon runtime, task scopes, UI bridges, i18n, desktop tray/notifications/single-instance services, durable tasks | No routes, downloads, maps or product policy |
| `egpui-build` / `egpui-manifest` | Manifest validation, resource indexing, platform bundle plans | Build-time contracts only |
| `nova-gfx` family | Backend-neutral graphics API and backends | Pure graphics library; see [CRATES](CRATES.md) |
| `bedrock-world` | Bedrock world, level.dat, NBT, players, chunks, versions | Owns Bedrock world semantics |
| `bedrock-leveldb` | Modified LevelDB storage engine | Storage mechanics only |
| `bedrock-map-render` | CPU tile rendering for worlds | No gpui dependency |
| `bedrock-scene` | Bedrock chunk and structure scene construction, materials and chunk boundaries | CPU-side geometry and material descriptions |
| `bedrock-light` | Bounded voxel sky/block-light propagation | No UI, GPU or world-storage dependency |
| `bedrock-block-model` | Resource-pack block model resolution | Produces model descriptions only |
| `bedrock-brarchive` | Read-only BRArchive v1 access | No extraction or decoding |
| `bedrock-voxel` | Image/OBJ to block placement plans | Does not write worlds |
| `bmcbl-plugin-api` / `-macros` | WASM plugin ABI, macros, `.bmcblx` packing | API version `1.0.0`, manifest schema `1` |

See [CRATES](CRATES.en.md) for the full catalog, status and boundaries.

## 4. Rendering stack

1. **gpui** turns layout/paint into an immutable `Scene` and a `PresentationPacket`; retained
   repaint, damage merging and partial-present policy belong to gpui.
2. **The gpui nova renderer** encodes the scene into `FrameUpload`, `RenderCommand` lists and
   `RenderPassCommands`; it owns atlases, blur, path masks, retained resources and submission
   tracking.
3. **nova-gfx** provides device/resource/pipeline/command/swapchain/surface primitives. Canonical
   entry points:
   - `PresentationDevice::render_and_present(&PresentFrameDescriptor)`
   - `PresentationDevice::render_to_textures(&[RenderPassCommands])`
   - `SurfaceDevice::{resize_swapchain, recreate_swapchain, swapchain_extent, resolve_composite_alpha}`
4. **Backends** implement the traits for DX11/DX12/Vulkan/OpenGL/Metal/WebGL. `gfx-core` is the
   UI-free, window-handle-free public contract.

Frame flow: platform input → gpui state update → element tree render/prepaint/paint → `Scene` +
`PresentationPacket` → nova encoding → gfx commands/offscreen passes → acquire/submit/present →
frame-ready callback or deferred submission tracking.

`present_region` is the graphics-level changed-area argument; `DirtyRegion`/damage merging belongs
to gpui.

Generic `RendererExtensionPass` plans are encoded by extensions, submitted before Root, element-layer
and backdrop consumers by GPUI's presentation owner, and then composed into the window. Producer
fences remain tracked if a later consumer fails. Extensions own neither windows nor
swapchains. Submission confirmation permits capture reuse; GPU completion separately permits
resource reclamation. Time-dependent extensions reuse immutable Paint without relaying out UI.
Windows presents on the separate `gpui-gpu-owner` thread. Window metrics expose host extension
preparation as `renderer_extension_prepare`, a subset of `renderer_scene_prepare`; do not add
them together or interpret either as GPU execution time. Analyze `offscreen_render` and native
backend waits separately.

The map's 3D preview selects the latest available complete game installation's vanilla resource stack; fallback
installations do not contribute cross-version overlays. The application owns image decoding and mip
generation: color images filter alpha coverage, while normal and MER/MERS maps filter linear data
channels. MERS alpha represents subsurface scattering, not opacity, and must not erase roughness.

Product-specific environment, fog and tone-mapping shaders belong to the application. BMCBL supplies
precompiled backend shaders through `gpui_3d::ScreenShader` and selects an effect with `ScreenProgram`;
artifacts for each provider type remain immutable. `gpui_3d` owns the generic screen pass, frame
parameter layout, resource and cache lifecycles, with built-in environment and tone curves when no
provider is specified.

### UI animation paths

Use GPUI's retained presentation lanes when only pixels change and layout and hit targets stay
fixed. Sample page and section position and opacity together; do not animate `left`, `top` or
margins on every frame. Move text, SVG, images and clipping in one composite for complex panels.
Switch to the new content immediately without waiting for the animation, and skip the slide
when reduced motion is enabled.

Use the layout lane for interactions that actually change size, layout, visible content or hit
targets, such as a dragged sheet, a collapsing list, scroll position or a changing counter.
Verify migrations with frame-by-frame displacement, frame intervals and a quick reversal.
Removing unused compatibility APIs alone is not a measured performance improvement.

## 5. Backend selection

- Windows default build: DX11 (target dependency) + DX12 + Vulkan + OpenGL; the application
  default backend is `dx11` and can be changed in settings.
- Linux: Vulkan (default) + OpenGL 4.5; Wayland/X11 is selected by the gpui platform layer.
- macOS: application support is in the planning and technical specification phase and is not
  yet available; GPUI maintains its Metal target implementation, which does not imply that
  the launcher or GDK game launch is available.
- WebGL is a stub and `gfx-metal` still has unimplemented offscreen paths; see each crate README.

### Application hooks and effect lifetime

Render-owned local state continues to use `gpui_hooks`. For application subscriptions,
background tasks and file observation independent of frame cadence, `src/ui/hooks/effect.rs`
provides dependency-driven effects: reuse unchanged dependencies, dispose the old resource before
installing a new dependency, and clean up when the owning view is destroyed. The Manage library uses
the shared hook in `src/ui/hooks/asset_changes.rs`: observe only the current instance, account and
asset type's direct directories and declared file dependencies, coalesce native events, and use
low-frequency metadata checks for missed events. The `manage/snapshots` domain normalizes asset
paths and updates snapshots and precisely affected image caches through the existing AssetChange
bridge. Never recursively poll world LevelDB or depend on game-process exit; changing scope must
cancel its old subscription and discard stale results. Render an existing snapshot for the exact
scope first, then revalidate asynchronously without clearing a warm list or blocking UI. Separate
disk observation revisions from presentation: identical content only advances the observation,
while an image-only change notifies its retained thumbnail Entity without writing the page-global
state. Insertions, removals, naming and sorting changes update the necessary list layout.

## 6. Runtime and threading

- **Foreground UI thread**: `gpui::App`/`Window`/renderer are owner-thread objects; GPU devices are
  not `Send`.
- **egpui runtime**: an application-owned Tokio runtime handles network/IO and a Rayon pool handles
  CPU-heavy work. `TaskScope` provides cancellation and terminal states; `UiHandle`,
  `UiStreamBridge` and `UiTaskBridge` coalesce results onto the GPUI foreground executor.
- **gpui_tokio**: adapts Tokio inside the GPUI task domain; never block the render path.
- **Plugins**: WASM plugins run sandboxed; host capabilities are exposed through
  capability/allowlist checks, and UI injection/events go through the plugin runtime instead of
  holding GPUI internals.

## 7. Application modules

| Path | Responsibility |
| --- | --- |
| `src/ui` | Current UI pages, components, windows and theme; rendering and UI coordination only |
| `src/old_ui` | Old UI pages, components and transient presentation state, backed by the same application services |
| `src/cli` | Terminal subcommands, output format and exit codes |
| `src/startup_args` | Program-startup arguments for shortcuts, file associations, the updater and legacy aliases |
| `src/core` | Minecraft/GDK, versions, accounts, CurseForge, maps, networking |
| `src/core/minecraft/game_package.rs` | Game package sources, cache policy, and acquisition shared by installation and import |
| `src/downloads` | Transfer tasks, concurrency, the Windows Update protocol, and integrity verification |
| `src/config` | Config structures, defaults, migration, persistence |
| `src/plugins` | Plugin loading, manifests, WASM sandbox, UI DSL, packing |
| `src/i18n` | Runtime localization |
| `src/tasks`, `src/utils`, `src/http`, `src/archive` | Supporting task, utility, HTTP and archive modules |
| `src/ui/window/map_viewer` | Map window: streaming tiles, chunk/record editing, structure import/export, 3D preview |
| `assets` | Build-time embedded resources and localization |

The main window host in `src/ui/interface.rs` mounts UI and Old UI on demand in a single
native window. They retain separate page state and share accounts, tasks, the plugin registry,
game instances and the independent map workspace. Both expose `app_state.interface` under
Settings → Appearance. New installations default to `ui`. Existing legacy configurations
without a selection open Old UI and offer the change after mandatory setup. Switching waits
for a successful write of `ui` or `old_ui`; keeping Old UI is an explicit choice. Reduced
motion bypasses the whole-window transition.

The map window streams visible tiles from the current viewport with cancellable generation,
decoding and caching; world writes require explicit confirmation and history capture.

The 3D editor selects columns in a discrete circle with a maximum radius of 256 chunks,
rejecting outside candidates before IO and meshing. A small neighboring cache margin is
retained; crossing the circle changes visibility on the corresponding stable scene nodes.
The application material-path cache is keyed by parsed resource definitions, resource-path
catalogs, pack order and index schema. Lookups never write to disk; the background worker
coalesces persistence.

## 8. Related documentation

- [BUILD_AND_TEST](BUILD_AND_TEST.en.md): build, features, test tiers
- [CONTRIBUTING](CONTRIBUTING.en.md): workflow and boundary checks
- [NAMING](NAMING.md): public/internal naming rules (Chinese)
- [CRATES](CRATES.en.md): crate catalog
