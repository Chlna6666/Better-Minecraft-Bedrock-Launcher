# Build and test

This is the entry point for building, feature selection, testing and troubleshooting the BMCBL
workspace. Commands are PowerShell-first; Linux differences are noted.

## 1. Toolchain

- Rust 1.101.0 stable (edition 2024), pinned by the root `rust-toolchain.toml` for local builds and CI. Rustup automatically selects or installs this toolchain inside the repository.
- Windows: MSVC toolchain and Windows 10/11 SDK; default target `x86_64-pc-windows-msvc`.
- Linux: `build-essential clang cmake libclang-dev llvm-dev ninja-build pkg-config`, plus
  `libasound2-dev libdbus-1-dev libegl1-mesa-dev libfontconfig1-dev libfreetype6-dev`,
  `libgl1-mesa-dev libpipewire-0.3-dev libssl-dev libudev-dev libvulkan-dev`,
  `libwayland-dev libx11-dev libx11-xcb-dev libxcb-*-dev libxcursor-dev libxi-dev`,
  `libxkbcommon-dev libxkbcommon-x11-dev libxrandr-dev nasm yasm`.
- `LIBCLANG_PATH`/`PATH` must resolve `libclang` (`libclang.dll` on Windows, `libclang.so` on
  Linux).
- Plugin development additionally needs `rustup target add wasm32-wasip2`.

## 2. Build and run

```powershell
cargo run --bin BMCBL
cargo build --release --bin BMCBL
```

The dev profile uses `opt-level = 3` with line-tables-only debug info; release uses fat LTO,
`panic = "abort"` and stripping for size.

### 2.1 Release size report

`build.rs` writes `resource_size_report.json` and `resource_size_report.txt` on every build,
covering images/icons (content deduplication plus release-only lossless PNG re-encoding), language
data and BLoader source/embedded bytes. The final EXE size is added after linking:

```powershell
pwsh -File scripts/size-report.ps1
pwsh -File scripts/size-report.ps1 -NoBuild
```

The script uses the same DX11-only build flags as the Windows release by default; `-NoBuild` reads existing
artifacts. Pass `-Baseline <json>` to compare against a baseline containing `exe_bytes`.
Raw resource/EXE measurements stay under `target/` and are not committed.

### Linux taskbar icons

Cargo compiles the multi-resolution PNGs and installation manifest in the current build's `OUT_DIR/linux-desktop/` via `build/linux_desktop.rs`. GPUI uses the same compiled artwork for X11 without startup resampling. Packaging installs the files listed by that manifest and the static desktop entries in `packaging/linux/`; pass the build's asset directory with `--desktop-assets`. CI selects the exact output directory from Cargo JSON build messages.

DEB and RPM delegate desktop registration to the package manager. AppImage and Flatpak use their own desktop integration mechanisms; a portable or source build without desktop integration can use the shell's generic icon on Wayland. Neither compilation nor launching the application modifies the user's desktop registration.

The launcher and its child windows use `io.github.chlna6666.BMCBL`, and Wine is matched only on `minecraft.windows.exe`, never a generic Wine or Steam class. Hicolor 1x/2x entries supply up to 512 physical pixels; nearest-neighbor sampling preserves the Minecraft pixel-art colors. Flatpak exports a namespaced game entry and relies on desktop support for `StartupWMClass`.

## 3. Features and backend matrix

Root package default features:

```toml
default = ["gpui-windows-dx12", "gpui-windows-vulkan", "gpui-opengl"]
```

Target-specific gpui_3d dependencies select the platform baseline and forward it to gpui: `nova-gfx-dx11` on Windows,
`nova-gfx-vulkan` (plus Wayland/X11) on Linux, and `nova-gfx-metal` on macOS (application support is in the planning and
technical specification phase and is not yet available).

| Platform | Included in default local builds | Default backend | Optional |
| --- | --- | --- | --- |
| Windows | DX11 + DX12 + Vulkan + OpenGL | DX11 | switch to any compiled backend in settings |
| Linux | Vulkan + OpenGL 4.5 | Vulkan | `gpui-opengl` is enabled by default |
| macOS | Metal | — | application support planned; technical specification phase |

`--no-default-features` keeps only the target-specific backend (Windows: DX11; Linux: Vulkan);
stable and nightly both use explicit release flags independent of the development defaults:

- Windows: `cargo build --release --bin BMCBL --locked --no-default-features` builds only DX11. Stable and nightly both package this single executable as a `BMCBL-x86_64-<tag>.windows.zst` update, a portable ZIP and a directory-selectable per-user installer.
- Linux: `cargo build --release --bin BMCBL --locked --no-default-features --features gpui-opengl` ships one Vulkan + OpenGL executable in DEB, RPM, AppImage and Flatpak packages.

Before packaging, CI checks the renderer crates and the shader payloads actually referenced by GPUI, GPUI 3D and the map editor in this build.
Enable other backends explicitly as needed:

```powershell
cargo run --bin BMCBL --no-default-features
cargo run --bin BMCBL --no-default-features --features gpui-opengl
cargo run --bin BMCBL --no-default-features --features gpui-windows-dx12
cargo run --bin BMCBL --no-default-features --features gpui-windows-vulkan
```

Backend compile boundary:

```powershell
cargo check -p gfx-dx11
cargo check -p gfx-dx12
cargo check -p gfx-vulkan
cargo check -p gfx-opengl
cargo check -p gfx-metal
cargo check -p gfx-webgl
cargo check -p gpui --no-default-features --features nova-gfx-dx12
```

`gfx-webgl` is a stub and `gfx-metal` still lacks offscreen rendering; DX11/DX12/Vulkan/OpenGL
are the actively maintained backends.

Windows packaging requires Python 3.14+ and NSIS 3 (older Python can use the `zstd` CLI):
```powershell
python scripts/package_windows.py --binary target/release/BMCBL.exe --output-dir dist/windows --tag v0.3.0 --channel stable --makensis "${env:ProgramFiles(x86)}/NSIS/makensis.exe"
```
Use an empty output directory. The updater is one checksummed Zstandard frame with a declared size and a SHA-256 round-trip check. Clients verify mirror downloads against the asset size and SHA-256 from GitHub's API; they never install a ZIP or Setup as an update. The canonical release links directly to manual downloads in a non-semver companion release such as `windows-downloads-v0_3_0`. Stable `v0.3.0` alone also publishes the raw EXE on the canonical release for old updaters. Never attach Setup or the portable ZIP to a canonical release.

## 4. Test tiers

### 4.1 Fast checks (no GPU)

```powershell
cargo check -p gfx-core -p gfx-dx11 -p gfx-dx12 -p gfx-vulkan -p gfx-opengl -p gfx-metal -p gfx-webgl
cargo check -p gpui --no-default-features --features "nova-gfx-dx11 nova-gfx-dx12 nova-gfx-vulkan nova-gfx-opengl"
cargo check -p gpui_3d
cargo check -p bmcbl
cargo test -p gfx-core
```

### 4.2 GPUI / nova unit tests

```powershell
$env:RUST_MIN_STACK = '67108864'
cargo test -p gpui --no-default-features --features nova-gfx-dx12 --lib platform::nova::
cargo test -p gpui --no-default-features --features nova-gfx-dx12 --lib animation::
```

### 4.3 Hardware gates (real GPU/window required)

These tests are `#[ignore]` by default and must be invoked explicitly:

```powershell
cargo test -p gfx-dx11 -- --ignored --nocapture --test-threads=1
cargo test -p gfx-dx12 -- --ignored --nocapture --test-threads=1
cargo test -p gfx-vulkan -- --ignored --nocapture --test-threads=1
cargo test -p gfx-opengl -- --ignored --nocapture --test-threads=1
```

Consumer-side glyph/image gate:

```powershell
cargo test -p gpui --no-default-features --features nova-gfx-dx12 --lib production_glyphs_and_images -- --ignored --nocapture --test-threads=1
```

### 4.4 Benchmarks (explicit feature)

```powershell
cargo bench --features bench-support
cargo bench --features bench-support --bench plugin_runtime
```

Benchmark output must not be committed under `docs/`.

## 4.1 Plugin runtime and example plugins

```powershell
# Plugin runtime unit tests (headless)
cargo test -p bmcbl_plugin_runtime

# End-to-end fixture: compile the example component, then run runtime integration tests
rustup target add wasm32-wasip2
cargo build --target wasm32-wasip2 --manifest-path examples/plugins/hello-wasm/Cargo.toml
cargo test -p bmcbl_plugin_runtime --test fixture -- --ignored

# Example packaging (build.rs auto_pack produces .bmcblx)
cargo build --release --target wasm32-wasip2 --manifest-path examples/plugins/hello-wasm/Cargo.toml
```

## 5. Formatting, lints and documentation checks

```powershell
# Format only the files touched by this change; historical files may have formatting drift.
rustfmt --edition 2024 <changed-files...>
cargo clippy -p gfx-core -- -D warnings
cargo clippy -p gpui --no-default-features --features nova-gfx-dx12 -- -D warnings

pwsh -File scripts/check-docs.ps1
pwsh -File scripts/check-nova-gfx-boundary.ps1
pwsh -File scripts/check-naming.ps1
```

Workspace lints: `unsafe_code = "warn"`, Clippy `all`/`pedantic` at warn level; library code
should avoid `unwrap()`, and every `unsafe` block needs a `// SAFETY:` explanation.

## 6. CI

`.github/workflows/compile-check.yml` runs on Windows and Linux:

1. install the pinned Rust 1.101.0 toolchain;
2. `cargo check -p bedrock-leveldb -p bedrock-world --all-features`;
3. `cargo build --lib`;
4. `cargo build --bin BMCBL`.

Release and nightly flows are defined in the Actions workflows and the root README's release
section.

## 7. Troubleshooting

- **`libclang` not found**: install LLVM, add `LLVM\bin` to `PATH`, set `LIBCLANG_PATH`.
- **Stale dependency/build artifacts**: run `cargo clean -p <crate>` first; only clear the whole
  `target` directory if necessary. Do not hand-edit `Cargo.lock`.
- **Windows test process stack failure (`0xc0000409`)**: raise the test thread stack
  (`RUST_MIN_STACK`) or split the test run by module; do not record it as a business failure.
- **Hardware tests are skipped**: pass `--ignored` and ensure a window/GPU is available.

## 8. Documentation and artefacts

- Test output, raw benchmark data, screenshots and logs do not belong in `docs/`.
- Commands in documentation must run against the current workspace; update this page when
  features or backends change.
