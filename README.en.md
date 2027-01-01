# Better Minecraft Bedrock Launcher (BMCBL)

[简体中文](README.md) | English

> **Original project and attribution:** This repository is the upstream source for [BMCBL](https://github.com/Chlna6666/Better-Minecraft-Bedrock-Launcher), developed and maintained by **Chlna6666 and contributors**. When reproducing or adapting copyrighted source from this project, retain applicable copyright, license, and upstream notices. Do not present copied implementations as independently authored. See [LICENSE](LICENSE) and [NOTICE.md](NOTICE.md).

BMCBL is a native Minecraft Bedrock Edition launcher written in Rust and GPUI.
The current generation is a native desktop application: Tauri, WebView, Vite and React
are no longer part of the main UI path.

> Windows 10/11 and Linux are officially supported. Linux runs GDK games through Proton/Wine.
> With RoundMCDev GDK-Proton and UMU, managed Xbox accounts can access profiles, gamer pictures,
> presence, friends and achievements. Realms availability depends on the account subscription,
> game version and Microsoft services.
> macOS support is in the planning and technical specification phase; application support is not yet available.

## Status

| Area | Status |
| --- | --- |
| UI | Native GPUI, no WebView |
| Windows 10 / 11 | Official support for launching UWP and GDK games |
| Linux | Official support for launching GDK games through Proton/Wine; managed Xbox sign-in uses RoundMCDev GDK-Proton and UMU |
| macOS | Planning and technical specification phase; application support not yet available |
| Release rendering backends | Windows: DX11; Linux: Vulkan (default) and OpenGL 4.5 |
| Plugins | WASM sandbox, plugin API `1.0.0`, manifest schema `1` |
| License | GPL-3.0 |

## Features

- Version discovery, download, installation and integrity checks for UWP/GDK Bedrock.
- Windows multi-account management: sign in, save, switch, revalidate and remove managed Xbox
  accounts alongside the Windows system account. The selected GDK player's data directory follows
  account changes.
- Xbox profiles, gamer pictures, presence, friends and achievements have been restored for managed
  accounts on Windows Win32 GDK and Linux Proton/Wine GDK paths. Availability depends on the game
  version, account permissions and network connectivity.
- Opt-in custom cloud saves for Windows Win32 GDK and Linux Proton (testing), and independent
  incremental world backups using HTTPS WebDAV, S3-compatible storage or a sync folder.
- CurseForge browsing/import and management of mods, resource packs, behavior packs, maps,
  screenshots and servers.
- Windows and Linux GDK instances can use the game default, an isolated instance folder, or a registered custom data directory. On Linux, the default follows the active Windows profile in the instance’s Wine/Proton prefix, not a fixed `steamuser` folder.
- Worlds, screenshots, and game options stay scoped to the player. Resource, behavior, skin, and cape packs also include `Shared` within the same data root. Instances may explicitly use the same custom directory; switching locations does not migrate existing saves.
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

## Windows downloads
Use the **Portable ZIP** (extract and run `BMCBL.exe`) or the **Installer** matching your architecture in the stable or nightly release notes. Windows x64 is supported; ARM64 builds are experimental and have not been tested for game compatibility on native hardware. The installer runs per user and lets you choose the directory. The `.windows.x64.zst` and `.windows.arm64.zst` files are for automatic updates of the corresponding launcher architecture, not game downloads. A translated x64 launcher on Windows ARM still uses the x64 update. Only stable `v0.3.0` also provides a raw EXE to migrate old launchers. Older launchers that skip it, including old nightlies, can update manually using the ZIP.

## Accounts and online services

- Windows system accounts continue to use Microsoft's official sign-in. BMCBL-managed accounts
  support verified game sessions on Windows Win32 GDK, including session revalidation and updates
  in compatible running games. UWP / AppContainer does not support BLoader-managed sessions.
- Linux reuses the same managed multi-account session data through the UMU
  (RoundMCDev GDK-Proton) runner. The launcher pre-fills a small one-time bootstrap frame
  (a local abstract Unix socket name plus a random key) into an anonymous stderr pipe;
  BLoader reopens its own fd 2 read-only through procfs inside the Wine process, reads the
  bootstrap frame, receives the full session frame over the abstract Unix socket after a
  same-user and one-time-key check, drains runner stderr, and forwards the session in-process
  to the Rust `xgameruntime.dll` downloaded from the BMCBL/xgameruntime GitHub release by the launcher (SHA-256 verified and cached after the first network fetch); refresh tokens are no longer
  written to the Wine registry, environment variables, command line or temporary files. The
  runtime implements XUser login and user state, token signing (including the achievements
  XSTS token), XGame, XSystem, XNetworking and XThreading so Xbox profiles, presence, friends
  and achievements can be read on Linux. Online availability still depends on account
  permissions, network and game version. Minecraft's own temporary cache is cleaned before
  launch and its CRT standard streams are not rebound during startup to avoid startup hangs,
  and the runtime clears the Xbox presence record when the game window closes or the process
  exits. Other ProtonGDK sources do not enable this login path yet.
- BLoader includes a Persona delisted-piece repair. When a saved character references a
  marketplace piece the catalog can no longer resolve, the game falls back to a default cast for
  the whole appearance. Using the game's own single-piece catalog searches, the loader rewrites the
  local appearance response to omit these unobtainable pieces without writing account data. It
  remembers them in the loader cache `cache/persona-unresolvable.json` and probes again after 30
  days.
- Official Xbox cloud sync depends on the game version and Microsoft services. It is independent
  of BMCBL's custom cloud saves.

## Custom cloud saves and incremental backups

- Use Cloud Save Settings to manage, test and switch named storage profiles for HTTPS WebDAV,
  S3-compatible object storage, or a local sync folder. Remote credentials are kept in the system
  credential store.
- Enable the BLoader custom cloud save provider in a Windows Win32 GDK or Linux Proton instance's
  settings to let compatible games read and write saves using the selected storage. This feature is
  opt-in and remains in testing; per-player storage isolation is enabled by default. On Linux the
  sealed credentials for remote storage travel to BLoader over the one-time managed session channel
  and are opened in-process; nothing is written to the Wine registry, environment or files, and sync
  folders are handed over as Wine `Z:` paths.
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

## Loader delivery

BMCBL uses its own [BLoader](https://github.com/Chlna6666/BLoader) native loader for
native mods and the Windows Win32 GDK XUser Bridge. BMCBL builds do not download or embed
BLoader or its crash logger. At launcher startup for enabled games, when enabling BLoader
in instance management, and when installing or launching a game that needs it, BMCBL
checks the official BLoader release for `*.windows.x64.zst` or `*.windows.arm64.zst` based on the
game executable's architecture, including Windows games under Linux/Wine. Standard ZIP files
are for developers and are not automatic update payloads. Only one verified current runtime is
retained per game architecture. Offline use is limited to that current runtime; known legacy
embedded pairs can be verified and migrated once, not retained as historical fallback.
First-time installations need the matching machine update package to have been published.

## Build and run

Requirements: stable Rust (edition 2024), MSVC + Windows SDK on Windows, LLVM/libclang for
build scripts. Plugin development additionally needs the `wasm32-unknown-unknown` target.

```powershell
cargo run --bin BMCBL
cargo build --release --bin BMCBL
```

Published binaries ship only DX11 on Windows and both Vulkan and OpenGL on Linux. Local Windows development builds also enable DX12, Vulkan and OpenGL through the root features; DX11 is the default backend.

## Documentation

- [Documentation index](docs/README.en.md)
- [Architecture](docs/ARCHITECTURE.en.md)
- [Build and test](docs/BUILD_AND_TEST.en.md)
- [Contributing](docs/CONTRIBUTING.en.md)
- [Crate catalog](docs/CRATES.en.md)
- [Command-line interface](docs/cli/README.en.md)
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
