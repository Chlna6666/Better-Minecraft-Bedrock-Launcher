# Changelog

All notable changes to Better Minecraft Bedrock Launcher are documented here.
The `Unreleased` section is a short, manually curated preview of the next stable
release. Stable release sections are archived automatically when a stable tag is
published. Nightly release notes are generated only on GitHub Releases and are
not copied into this file.

## [Unreleased]

## [0.3.2] - 2027-01-01
## [0.3.1] - 2027-01-01
## [0.3.0] - 2026-12-31
- Windows CLI/主程序控制台改为 Unicode 输出：真实控制台使用 WriteConsoleW (UTF-16)，管道与重定向文件保持 UTF-8；日志、CLI 启动信息、参数帮助和错误通道统一兼容非 UTF-8 代码页。仅在成功协商 VT 输出模式后显示 ANSI 彩色，不支持时回退纯文本，不修改 Minecraft/第三方 Mod 的全局代码页。
## [0.2.2] - 2026-10-08
## [0.2.1] - 2026-10-07
## [0.2.1] - 2026-10-07
## [0.2.0] - 2026-09-13
## [0.2.0] - 2026-09-13
### Highlights

- Added a Windows system-local Xbox account entry alongside BMCBL-managed
  multi-account sessions. BMCBL now probes the official system Gaming Runtime
  directly, without starting Minecraft or loading BLoader, to read the silent
  default user's sign-in state, XUID, Gamertag, and gamer picture. The local
  entry remains visible as `not signed in` when no default user is available;
  selecting it skips BMCBL preauthentication and the BLoader secure pipe so the
  game keeps the Microsoft official XUser login flow.

- Added cache-first Xbox profile images for saved multi-account sessions on both
  Windows and Linux. BMCBL renders each account's local cached avatar first,
  falls back to the Lucide user icon when no cache exists, and refreshes the
  network image in the background without blocking login, account switching,
  or GPUI rendering. Windows system-local gamer pictures share the same
  `cache/xbox/avatars` storage and content-addressed PNG format.

- Rewrote the bundled NetherNet transport (`crates/bedrock-nethernet`) as a
  layered, zero-copy implementation with its wire format verified byte-for-byte
  against go-nethernet, including its own test vectors. Fixed two hard 64 KiB
  ceilings in webrtc-rs that silently broke every game packet above that size:
  the SCTP send limit is now raised to 256 KiB, and the data channels are
  detached so the read loop uses a buffer sized for NetherNet's 256 KiB
  segments rather than the built-in 65535-byte one. Also added the full
  `CONNECTERROR` code table, a `Signaling` abstraction, discovery entry
  expiry, per-source rate limiting, and session statistics. The public API is
  unchanged.

- Replaced the vendored bedrock-crustaceans RakNet crates with an in-house
  implementation (`crates/raknet`): go-raknet-style connection model on a
  zero-copy (`bytes::Bytes`) reliability engine with proper reliable-frame
  deduplication, RFC 6298 retransmission timing, AIMD congestion control,
  u24 sequence-wrap safety, and hardening limits for split reassembly and
  ordering buffers. The tokio driver keeps the previous `raknet_tokio::prelude`
  API (no caller changes) while removing the per-send actor round-trips;
  loopback throughput improved from 5.6 MiB/s to 78 MiB/s in the bundled
  benchmark. go-raknet host interop (cookie echo, negative client GUID) is
  preserved.

- Added a version-management flow for custom icons, thumbnails, version settings,
  and generated Minecraft entity icon assets.
- Reworked the map viewer around visible-tile demand loading, render sessions,
  viewport generations, query budgets, metadata caching, tile planning, 2D/3D
  previews, editing history, structure import/export, and selection workflows.
- Improved launcher workflows for local version discovery, AppX/GDK prerequisites,
  task scheduling, archive handling, music playback ordering, and settings state.
- Moved management-page business reads and parsing into hidden Tokio services,
  while invalidating route-scoped requests when views are released or recreated,
  so completed version/resource scans cannot leave the UI stuck loading or flood
  the task page. Tokio async and blocking capacity now scale to twice the
  available logical CPU count, and capacity is released only when the underlying
  blocking operation actually exits.
- Expanded GPUI/Nova rendering support for frame lifecycle, image painting,
  upload/resource handling, DX12/Vulkan paths, native text backends, font catalogs,
  and small-text rasterization.
- Added localization and documentation updates covering architecture boundaries,
  rendering internals, project structure, UI conventions, and version icon behavior.

### Build And Release

- Bumped the application package version to `0.2.0` and enabled WebP decoding for
  image assets.
- Updated GitHub Actions to checkout the public `BE-Community-Dev` crates in the
  sibling layout required by the existing Cargo path dependencies, without tokens.
- Removed bundled font files from the repository and kept local agent/planning
  artifacts ignored.

### Maintenance

- Added a repository-local commit message hook and Chinese Conventional Commits
  documentation for consistent contribution history.

## Release Notes

- Stable tags matching `v<major>.<minor>.<patch>` trigger the Windows release
  workflow.
- Nightly tags are created weekly when the default branch has new commits and
  are published as prereleases.
- GitHub Actions generates release notes from commits since the previous stable
  tag and uploads the Windows x86_64 executable to GitHub Releases.
