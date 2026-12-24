# Better Minecraft Bedrock Launcher (BMCBL)

[简体中文](README.md) | English

> **Original project and attribution:** This repository is the upstream source for [BMCBL](https://github.com/Chlna6666/Better-Minecraft-Bedrock-Launcher), developed and maintained by **Chlna6666 and contributors**. When reproducing or adapting copyrighted source from this project, retain applicable copyright, license, and upstream notices. Do not present copied implementations as independently authored. See [LICENSE](LICENSE) and [NOTICE.md](NOTICE.md).

BMCBL is a native Minecraft Bedrock Edition launcher written in Rust and GPUI.
The current generation is a native desktop application: Tauri, WebView, Vite and React
are no longer part of the main UI path.

> Platform status: Windows 10/11 is the primary supported platform. Linux is in testing
> (GDK games can run through Proton/Wine, but Xbox achievements and presence are incomplete).
> macOS support is in the planning and technical specification phase; application support is not yet available.

## Status

| Area | Status |
| --- | --- |
| UI | Native GPUI, no WebView |
| Primary platform | Windows 10 / Windows 11 |
| Linux | Testing: Proton/Wine GDK launch works; achievements/presence incomplete |
| macOS | Planning and technical specification phase; application support not yet available |
| Rendering | GPUI nova-gfx path: DX11, DX12, Vulkan, OpenGL 4.5 on Windows (default DX11); Vulkan + OpenGL on Linux (default Vulkan) |
| Plugins | WASM sandbox, plugin API `1.0.0`, manifest schema `1` |
| License | GPL-3.0 |

## Features

- Version discovery, download, installation and integrity checks for UWP/GDK Bedrock.
- Windows multi-account management: sign in, save, switch, revalidate and remove managed Xbox
  accounts alongside the Windows system account. The selected GDK player's data directory follows
  account changes.
- Xbox profiles, gamer pictures, presence, friends and achievements have been restored for managed
  accounts on Windows Win32 GDK. Availability depends on the game version, account permissions and
  network connectivity.
- Opt-in custom cloud saves for Windows Win32 GDK (testing), and independent incremental world
  backups using HTTPS WebDAV, S3-compatible storage or a sync folder.
- CurseForge browsing/import and management of mods, resource packs, behavior packs, maps,
  screenshots and servers.
- Skin management and previews, including 4D/custom geometry skins.
- Map editing is in testing; back up your world before using the editor.
- Advanced map editor: streaming 2D tiles and an independent 3D editor with multiple selection
  regions, axis handles, brush placement, cuboid/ellipsoid fill, material replacement, clearing,
  copy/paste and shared undo/redo history.
- A shared, version-aware block catalog in 2D and 3D supports ID and localized-name search, Tab
  completion and valid custom blocks from enabled content packs.
- Direct model, image-to-block, map-art and structure imports in the 3D editor, with independent
  configuration, preview and placement interfaces.
- 3D model import: OBJ (with its MTL), glTF and GLB models can be converted to blocks, previewed,
  positioned, rotated and mirrored before writing to the world.
- Image import: PNG, JPG, TGA and WebP images can be converted to block structures with adjustable
  output size, dithering and depth, then previewed before placement.
- `.mcstructure` import/export, chunk/record editing and player tools in the map editor.
- Enabled plugins can register interactive pages under Tools. PaperConnect is developed as a separate Wasm plugin.
- WASM plugin host with capability-based permissions and UI injection.
- Instance statistics: total playtime, launch count, last played, an activity calendar and daily
  charts with per-day details on hover or click.
- Runtime i18n (Simplified/Traditional Chinese, English, Japanese, Korean), themes, fonts,
  renderer/adapter selection and diagnostics.

## Accounts and online services

- Windows system accounts continue to use Microsoft's official sign-in. BMCBL-managed accounts
  support verified game sessions on Windows Win32 GDK, including session revalidation and updates
  in compatible running games. UWP / AppContainer does not support BLoader-managed sessions.
- Linux GDK login is provided through WineGDK / Proton. RoundMCDev / UMU is the currently
  documented supported login path; achievements and presence on Linux remain in testing.
- Official Xbox cloud sync depends on the game version and Microsoft services. It is independent
  of BMCBL's custom cloud saves.

## Custom cloud saves and incremental backups

- Use Cloud Save Settings to manage, test and switch named storage profiles for HTTPS WebDAV,
  S3-compatible object storage, or a local sync folder. Remote credentials are kept in the system
  credential store.
- Enable the BLoader custom cloud save provider in a Windows Win32 GDK instance's settings to let
  compatible games read and write saves using the selected storage. This feature is opt-in and
  remains in testing; per-player storage isolation is enabled by default.
- Open Maps → Cloud Saves in an instance to browse remote custom saves, export copies and back
  them up without starting the game. Local official Xbox WGS cache copies can also be read and
  exported; BMCBL does not directly access or modify official saves on Microsoft's cloud.
- Independent world backups use content-addressed incremental snapshots and transfer only missing
  data blocks. Browse snapshot history, verify integrity, restore to a new location or export a
  `.mcworld` for import preview without overwriting an existing world.
- Close the game and map editor before backing up or importing. Independent backups do not
  automatically migrate official saves or resolve Xbox cloud sync conflicts. Custom cloud saves
  do not replace or change Xbox sign-in.

## Architecture

```text
src/ui            GPUI pages, components, windows, map viewer
src/core          Minecraft/GDK, versions, accounts, CurseForge, maps, networking
src/downloads     download tasks, WU protocol, verification
src/config        configuration and migration
src/plugins       WASM plugin host
crates/egpui      desktop host, Tokio/Rayon runtime, UI bridges, i18n
crates/gpui/gpui       GPUI UI core and nova renderer
crates/gpui/gpui_3d    3D scene preparation and scene-view extension
crates/nova-gfx   backend-neutral graphics API and backends
crates/bedrock-*  Bedrock world/storage/render/model crates
crates/bmcbl-plugin-api  plugin ABI and packing tools
```

See [docs/ARCHITECTURE.en.md](docs/ARCHITECTURE.en.md) and [docs/CRATES.en.md](docs/CRATES.en.md)
for the full layering, crate catalog and the gpui/nova-gfx boundary rules.

## Build and run

Requirements: stable Rust (edition 2024), MSVC + Windows SDK on Windows, LLVM/libclang for
build scripts. Plugin development additionally needs the `wasm32-unknown-unknown` target.

```powershell
cargo run --bin BMCBL
cargo build --release --bin BMCBL
```

Windows builds DX11 by default (target dependency) and enables DX12/Vulkan/OpenGL through the
root features. The in-app default backend is DX11 and can be changed in settings.

## Documentation

- [Documentation index](docs/README.en.md)
- [Architecture](docs/ARCHITECTURE.en.md)
- [Build and test](docs/BUILD_AND_TEST.en.md)
- [Contributing](docs/CONTRIBUTING.en.md)
- [Crate catalog](docs/CRATES.en.md)
- [Command-line interface](docs/CLI.en.md)
- [Startup arguments](docs/STARTUP_ARGUMENTS.en.md)
- [Naming rules](docs/NAMING.md) (Chinese)
- [Changelog](CHANGELOG.md)

## Development rules

- Do not reintroduce Tauri/WebView/Vite/React as the main UI stack.
- `nova-gfx` is a graphics library: it must not contain UI framework concepts or GPUI code.
- `gpui` consumes `gfx-core` capability traits; it must not call backend-specific inherent
  methods.
- Put IO, parsing, downloads and persistence in `src/core`, `src/downloads` or `src/config`,
  not in `src/ui` render paths.
- Documentation must match code. Do not commit test output, raw benchmark data, rename histories
  or dated plans under `docs/`.

## License

GPL-3.0. See [LICENSE](LICENSE). The project is for learning, research and community use.
