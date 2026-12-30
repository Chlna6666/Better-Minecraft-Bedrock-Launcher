#![expect(
    unsafe_code,
    reason = "Windows version-resource APIs expose fixed file info through a native pointer"
)]

use std::collections::{BTreeMap, HashMap, hash_map::DefaultHasher};
use std::env;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Command;

use pelite::pe64::{Pe, PeFile};

mod build {
    pub mod entity_avatar;
    pub mod linux_desktop;
    pub mod locales;
    pub mod vibrant;
}

const CIK_MIN_BYTES: usize = 0x30;
const RELEASE_CIK_GUID_BYTES_LE_HEX: &str = "91e7b9bd7cc93437e1a8bc602552df06";
const PREVIEW_CIK_GUID_BYTES_LE_HEX: &str = "3fd6491ff58b8d1fed7edbd89477dad9";
const UTF8_REPLACEMENT_BYTES: &[u8] = &[0xef, 0xbf, 0xbd];

#[repr(C)]
#[allow(non_snake_case)]
struct VsFixedFileInfoWin32 {
    dwSignature: u32,
    dwStrucVersion: u32,
    dwFileVersionMS: u32,
    dwFileVersionLS: u32,
    dwProductVersionMS: u32,
    dwProductVersionLS: u32,
    dwFileFlagsMask: u32,
    dwFileFlags: u32,
    dwFileOS: u32,
    dwFileType: u32,
    dwFileSubtype: u32,
    dwFileDateMS: u32,
    dwFileDateLS: u32,
}

fn resolve_build_version() -> String {
    let version = env::var("BMCBL_BUILD_VERSION")
        .ok()
        .filter(|version| !version.trim().is_empty())
        .unwrap_or_else(|| env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.1.0".to_string()));
    let version = version.trim().trim_start_matches(['v', 'V']);
    assert!(
        !version.is_empty() && !version.contains('\r') && !version.contains('\n'),
        "BMCBL_BUILD_VERSION must be a non-empty single-line version"
    );
    version.to_string()
}

fn resolve_build_channel(build_version: &str) -> &'static str {
    match env::var("BMCBL_BUILD_CHANNEL") {
        Ok(channel) => match channel.trim().to_ascii_lowercase().as_str() {
            "stable" => "stable",
            "nightly" => "nightly",
            _ => panic!("BMCBL_BUILD_CHANNEL must be either stable or nightly"),
        },
        Err(env::VarError::NotPresent) => {
            if build_version
                .split_once('-')
                .is_some_and(|(_, prerelease)| prerelease.starts_with("nightly."))
            {
                "nightly"
            } else {
                "stable"
            }
        }
        Err(error) => panic!("failed to read BMCBL_BUILD_CHANNEL: {error}"),
    }
}

#[cfg(windows)]
fn compile_windows_resources() {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());

    let icon_path = manifest_dir.join("assets").join("icons").join("icon.ico");
    let windows_manifest_path = manifest_dir.join("assets").join("windows.manifest.xml");

    // 获取包信息
    let pkg_version = resolve_build_version();
    let pkg_description = env::var("CARGO_PKG_DESCRIPTION").unwrap_or_else(|_| String::new());
    let pkg_authors = env::var("CARGO_PKG_AUTHORS").unwrap_or_else(|_| String::new());

    // 解析版本号 (major.minor.patch.build)
    let version_core = pkg_version.split('-').next().unwrap_or(&pkg_version);
    let version_core = version_core.split('+').next().unwrap_or(version_core);
    let version_parts: Vec<&str> = version_core.split('.').collect();
    let file_version = if version_parts.len() >= 3 {
        format!(
            "{}.{}.{}.0",
            version_parts[0], version_parts[1], version_parts[2]
        )
    } else {
        format!("{}.0", version_core)
    };

    // 获取 Git 提交哈希
    let git_hash = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .and_then(|out| {
            if out.status.success() {
                String::from_utf8(out.stdout).ok()
            } else {
                None
            }
        })
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "unknown".to_string());

    // 使用 winres 编译 Windows 资源（图标和版本信息）
    let mut res = winres::WindowsResource::new();

    // 设置图标
    if icon_path.exists() {
        res.set_icon(icon_path.to_str().unwrap());
    } else {
        println!("cargo:warning=Missing icon at {}", icon_path.display());
    }

    if !windows_manifest_path.is_file() {
        panic!(
            "BMCBL Windows manifest is required at {}",
            windows_manifest_path.display()
        );
    }
    println!("cargo:rerun-if-changed={}", windows_manifest_path.display());
    let windows_manifest_path = windows_manifest_path.to_string_lossy().into_owned();
    res.set_manifest_file(&windows_manifest_path);

    // 设置版本信息
    res.set("FileVersion", &file_version);
    res.set("ProductVersion", &pkg_version);

    // 设置应用程序信息
    res.set("FileDescription", &pkg_description);
    res.set("ProductName", "BMCBL");
    res.set("OriginalFilename", "BMCBL.exe");
    res.set("InternalName", "BMCBL");

    // 设置版权信息
    let authors = if pkg_authors.is_empty() {
        "Chlna6666".to_string()
    } else {
        pkg_authors.replace(':', ", ")
    };
    res.set("LegalCopyright", &format!("Copyright (C) 2026 {}", authors));
    res.set("LegalTrademarks", "");

    // 设置编译信息
    res.set("BuildNumber", &git_hash);
    res.set("Comments", &format!("Git: {}", git_hash));

    // 编译资源
    res.compile()
        .unwrap_or_else(|error| panic!("Failed to compile Windows resources: {error}"));
}

/// 递归扫描目录，收集所有文件及其相对路径
fn collect_assets_recursive(dir: &Path, base_dir: &Path, result: &mut Vec<(String, PathBuf)>) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_assets_recursive(&path, base_dir, result);
            } else if path.is_file() {
                if let Some(rel) = path.strip_prefix(base_dir).ok() {
                    let rel_str = rel.to_string_lossy().replace('\\', "/");
                    result.push((rel_str, path.clone()));
                }
            }
        }
    }
}

#[derive(Default)]
struct BundleReport {
    name: &'static str,
    source_files: usize,
    source_bytes: u64,
    unique_files: usize,
    unique_source_bytes: u64,
    embedded_bytes: u64,
}

fn content_hash(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

fn write_if_changed(path: &Path, bytes: &[u8]) {
    if fs::read(path).ok().as_deref() == Some(bytes) {
        return;
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .unwrap_or_else(|error| panic!("failed to create {}: {error}", parent.display()));
    }
    fs::write(path, bytes)
        .unwrap_or_else(|error| panic!("failed to write {}: {error}", path.display()));
}

/// Re-encode a PNG losslessly when the result is smaller. This is only used
/// for release builds so debug builds stay fast and keep the original bytes.
fn optimize_png_bytes(bytes: &[u8]) -> Option<Vec<u8>> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let mut options = oxipng::Options::from_preset(2);
    options.strip = oxipng::StripChunks::None;
    match oxipng::optimize_from_memory(bytes, &options) {
        Ok(optimized) if optimized.len() < bytes.len() => Some(optimized),
        Ok(_) => None,
        Err(error) => {
            println!("cargo:warning=oxipng skipped an asset: {error}");
            None
        }
    }
}

/// Configuration for one generated embedded-assets module. JS/TS-style parameter
/// object so the caller supplies named fields instead of eight positionals.
struct EmbeddedAssetsOptions<'a> {
    assets_root: &'a Path,
    virtual_prefix: &'a str,
    bundle_name: &'static str,
    out_file_name: &'a str,
    load_fn_name: &'a str,
    list_fn_name: &'a str,
    static_prefix: &'a str,
    optimize_png: bool,
}

fn generate_embedded_assets_rs(options: EmbeddedAssetsOptions<'_>) -> BundleReport {
    let EmbeddedAssetsOptions {
        assets_root,
        virtual_prefix,
        bundle_name,
        out_file_name,
        load_fn_name,
        list_fn_name,
        static_prefix,
        optimize_png,
    } = options;
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let out_rs = out_dir.join(out_file_name);
    let embedded_dir = out_dir.join("embedded_assets").join(virtual_prefix);
    let mut assets: Vec<(String, PathBuf)> = Vec::new();
    collect_assets_recursive(assets_root, assets_root, &mut assets);

    assets.sort_by(|left, right| left.0.cmp(&right.0));

    struct UniqueAsset {
        original: Vec<u8>,
        embedded: Vec<u8>,
        embedded_path: PathBuf,
    }

    let mut report = BundleReport {
        name: bundle_name,
        ..BundleReport::default()
    };
    let mut unique_assets: Vec<UniqueAsset> = Vec::new();
    let mut hash_to_indices: HashMap<u64, Vec<usize>> = HashMap::new();
    let mut asset_ids: Vec<usize> = Vec::with_capacity(assets.len());

    for (_, full_path) in &assets {
        let bytes = fs::read(full_path)
            .unwrap_or_else(|error| panic!("failed to read {}: {error}", full_path.display()));
        report.source_files += 1;
        report.source_bytes += bytes.len() as u64;

        let hash = content_hash(&bytes);
        let mut matching_id = None;
        if let Some(indices) = hash_to_indices.get(&hash) {
            for &index in indices {
                if unique_assets[index].original == bytes {
                    matching_id = Some(index);
                    break;
                }
            }
        }

        let id = match matching_id {
            Some(index) => index,
            None => {
                let index = unique_assets.len();
                unique_assets.push(UniqueAsset {
                    original: bytes,
                    embedded: Vec::new(),
                    embedded_path: embedded_dir.join(format!("{index}.bin")),
                });
                hash_to_indices.entry(hash).or_default().push(index);
                index
            }
        };
        asset_ids.push(id);
    }

    for (index, asset) in unique_assets.iter_mut().enumerate() {
        let optimized = if optimize_png {
            optimize_png_bytes(&asset.original)
        } else {
            None
        };
        asset.embedded = optimized.unwrap_or_else(|| asset.original.clone());
        report.unique_files += 1;
        report.unique_source_bytes += asset.original.len() as u64;
        report.embedded_bytes += asset.embedded.len() as u64;
        let embedded_path = embedded_dir.join(format!("{index}.bin"));
        write_if_changed(&embedded_path, &asset.embedded);
        asset.embedded_path = embedded_path;
    }

    let mut statics = String::new();
    for (index, asset) in unique_assets.iter().enumerate() {
        let escaped = asset.embedded_path.to_string_lossy().replace('\\', "\\\\");
        statics.push_str(&format!(
            "static {static_prefix}_ASSET_{index}: &[u8] = include_bytes!(r\"{escaped}\");\n"
        ));
    }

    let mut match_arms = String::new();
    let mut list_items = String::new();
    for ((rel_path, _), id) in assets.iter().zip(asset_ids.iter()) {
        let path_str = format!("{virtual_prefix}/{rel_path}");
        let static_name = format!("{static_prefix}_ASSET_{id}");
        match_arms.push_str(&format!(
            "        \"{path_str}\" => Ok(Some(std::borrow::Cow::Borrowed({static_name}))),\n"
        ));
        list_items.push_str(&format!("        \"{path_str}\".into(),\n"));
    }

    let code = format!(
        r#"// Auto-generated by build.rs. Do not edit.
// Generated at: {}
// Total assets: {}
// Unique embedded assets: {}

{statics}
pub fn {load_fn_name}(path: &str) -> gpui::Result<Option<std::borrow::Cow<'static, [u8]>>> {{
    match path {{
{match_arms}        _ => Ok(None),
    }}
}}

pub fn {list_fn_name}() -> Vec<gpui::SharedString> {{
    vec![
{list_items}    ]
}}
"#,
        chrono::Utc::now().to_rfc3339(),
        assets.len(),
        unique_assets.len()
    );

    write_if_changed(&out_rs, code.as_bytes());
    println!("cargo:rerun-if-changed={}", assets_root.display());
    report
}

/// 生成图片资源与图标资源的嵌入代码
fn generate_asset_bundles_rs() -> (BundleReport, BundleReport) {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let images_dir = manifest_dir.join("assets").join("images");
    let icons_dir = manifest_dir.join("assets").join("icons");
    let optimize_png = env::var("PROFILE").as_deref() == Ok("release");

    let images = generate_embedded_assets_rs(EmbeddedAssetsOptions {
        assets_root: &images_dir,
        virtual_prefix: "images",
        bundle_name: "images",
        out_file_name: "image_assets.rs",
        load_fn_name: "load_image_asset",
        list_fn_name: "list_image_assets",
        static_prefix: "IMAGE",
        optimize_png,
    });
    let icons = generate_embedded_assets_rs(EmbeddedAssetsOptions {
        assets_root: &icons_dir,
        virtual_prefix: "icons",
        bundle_name: "icons",
        out_file_name: "icon_assets.rs",
        load_fn_name: "load_icon_asset",
        list_fn_name: "list_icon_assets",
        static_prefix: "ICON",
        optimize_png,
    });
    (images, icons)
}

fn generate_embedded_bloader() -> u64 {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let source_path = manifest_dir.join("assets").join("bin").join("BLoader.dll");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let compressed_path = out_dir.join("BLoader.dll.zst");

    println!("cargo:rerun-if-changed={}", source_path.display());
    let source = fs::read(&source_path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", source_path.display()));
    let file = PeFile::from_bytes(&source)
        .unwrap_or_else(|error| panic!("failed to parse {} as PE: {error}", source_path.display()));
    let resources = file.resources().unwrap_or_else(|error| {
        panic!(
            "failed to read resources from {}: {error}",
            source_path.display()
        )
    });
    let version_info = resources.version_info().unwrap_or_else(|error| {
        panic!(
            "failed to read version info from {}: {error}",
            source_path.display()
        )
    });
    let fixed = version_info
        .fixed()
        .unwrap_or_else(|| panic!("missing fixed version info in {}", source_path.display()));
    // SAFETY: pelite returns a valid VS_FIXEDFILEINFO-compatible resource blob.
    let info = unsafe { &*(fixed as *const _ as *const VsFixedFileInfoWin32) };
    let version = [
        ((info.dwFileVersionMS >> 16) & 0xFFFF) as u64,
        (info.dwFileVersionMS & 0xFFFF) as u64,
        ((info.dwFileVersionLS >> 16) & 0xFFFF) as u64,
        (info.dwFileVersionLS & 0xFFFF) as u64,
    ];
    let version_string = version
        .iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(".");
    println!("cargo:rustc-env=BMCBL_BLOADER_VERSION={version_string}");

    let compressed = zstd::stream::encode_all(source.as_slice(), 19)
        .unwrap_or_else(|error| panic!("failed to compress {}: {error}", source_path.display()));
    let compressed_len = compressed.len() as u64;
    fs::write(&compressed_path, compressed).unwrap_or_else(|error| {
        panic!(
            "failed to write embedded BLoader payload {}: {error}",
            compressed_path.display()
        )
    });
    compressed_len
}

fn generate_embedded_bloader_crash_logger() -> u64 {
    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let source_path = manifest_dir
        .join("assets")
        .join("bin")
        .join("BLoaderCrashLogger.exe");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let compressed_path = out_dir.join("BLoaderCrashLogger.exe.zst");

    println!("cargo:rerun-if-changed={}", source_path.display());
    let source = fs::read(&source_path).unwrap_or_else(|error| {
        panic!("failed to read {}: {error}", source_path.display())
    });
    let compressed = zstd::stream::encode_all(source.as_slice(), 19).unwrap_or_else(|error| {
        panic!("failed to compress {}: {error}", source_path.display())
    });
    let compressed_len = compressed.len() as u64;
    fs::write(&compressed_path, compressed).unwrap_or_else(|error| {
        panic!(
            "failed to write embedded BLoader crash logger payload {}: {error}",
            compressed_path.display()
        )
    });
    compressed_len
}

fn file_bytes(path: &Path) -> u64 {
    fs::metadata(path)
        .map(|metadata| metadata.len())
        .unwrap_or(0)
}

fn locale_source_stats(manifest_dir: &Path) -> (usize, u64) {
    let locale_root = manifest_dir.join("assets").join("locales");
    let mut files = 0usize;
    let mut bytes = 0u64;
    for code in ["zh-CN", "zh-TW", "en-US", "ja-JP", "ko-KR"] {
        for path in [
            locale_root.join(format!("{code}.lang")),
            locale_root.join("extra").join(format!("{code}.lang")),
        ] {
            if path.is_file() {
                files += 1;
                bytes += file_bytes(&path);
            }
        }
    }
    (files, bytes)
}

/// Write a machine-readable resource size report next to the generated assets.
///
/// The final executable is linked after this build script runs, so its size is
/// measured by scripts/size-report.ps1 and is intentionally reported as null
/// here. The report still records the complete embedded-resource contribution.
/// Inputs for the generated resource-size report.
struct ResourceSizeReport<'a> {
    out_dir: &'a Path,
    manifest_dir: &'a Path,
    images: &'a BundleReport,
    icons: &'a BundleReport,
    bloader_embedded: u64,
}

fn write_resource_size_report(report: ResourceSizeReport<'_>) {
    let ResourceSizeReport {
        out_dir,
        manifest_dir,
        images,
        icons,
        bloader_embedded,
    } = report;
    let (locale_source_files, locale_source_bytes) = locale_source_stats(manifest_dir);
    let locales_embedded = file_bytes(&out_dir.join("locales.bin"));
    let bloader_source_bytes =
        file_bytes(&manifest_dir.join("assets").join("bin").join("BLoader.dll"));
    let images_dedup_saved = images
        .source_bytes
        .saturating_sub(images.unique_source_bytes);
    let icons_dedup_saved = icons.source_bytes.saturating_sub(icons.unique_source_bytes);
    let images_optimized_saved = images
        .unique_source_bytes
        .saturating_sub(images.embedded_bytes);
    let icons_optimized_saved = icons
        .unique_source_bytes
        .saturating_sub(icons.embedded_bytes);
    let bloader_compressed_saved = bloader_source_bytes.saturating_sub(bloader_embedded);
    let source_total = images
        .source_bytes
        .saturating_add(icons.source_bytes)
        .saturating_add(locale_source_bytes)
        .saturating_add(bloader_source_bytes);
    let embedded_total = images
        .embedded_bytes
        .saturating_add(icons.embedded_bytes)
        .saturating_add(locales_embedded)
        .saturating_add(bloader_embedded);

    let report = serde_json::json!({
        "profile": env::var("PROFILE").unwrap_or_default(),
        "assets": {
            "images": {
                "name": images.name,
                "source_files": images.source_files,
                "source_bytes": images.source_bytes,
                "unique_files": images.unique_files,
                "unique_source_bytes": images.unique_source_bytes,
                "embedded_bytes": images.embedded_bytes,
                "deduplicated_saved_bytes": images_dedup_saved,
                "optimized_saved_bytes": images_optimized_saved,
            },
            "icons": {
                "name": icons.name,
                "source_files": icons.source_files,
                "source_bytes": icons.source_bytes,
                "unique_files": icons.unique_files,
                "unique_source_bytes": icons.unique_source_bytes,
                "embedded_bytes": icons.embedded_bytes,
                "deduplicated_saved_bytes": icons_dedup_saved,
                "optimized_saved_bytes": icons_optimized_saved,
            }
        },
        "locales": {
            "source_files": locale_source_files,
            "source_bytes": locale_source_bytes,
            "embedded_bytes": locales_embedded,
        },
        "bloader": {
            "source_bytes": bloader_source_bytes,
            "embedded_bytes": bloader_embedded,
            "compressed_saved_bytes": bloader_compressed_saved,
        },
        "totals": {
            "source_bytes": source_total,
            "embedded_bytes": embedded_total,
            "deduplicated_saved_bytes": images_dedup_saved.saturating_add(icons_dedup_saved),
            "optimized_saved_bytes": images_optimized_saved.saturating_add(icons_optimized_saved),
            "bloader_compressed_saved_bytes": bloader_compressed_saved,
        },
        "final_exe_bytes": null,
        "final_exe_note": "Measured after link by scripts/size-report.ps1."
    });

    let json = serde_json::to_vec_pretty(&report).expect("serialize resource size report");
    write_if_changed(&out_dir.join("resource_size_report.json"), &json);

    let summary = format!(
        "BMCBL resource size report ({})\n\
         images: {} files -> {} unique, {} -> {} bytes (dedupe {}, optimize {})\n\
         icons: {} files -> {} unique, {} -> {} bytes (dedupe {}, optimize {})\n\
         locales: {} files, {} -> {} bytes\n\
         bloader: {} -> {} bytes (compressed {})\n\
         total: {} -> {} embedded bytes\n\
         final EXE: measured after link by scripts/size-report.ps1\n",
        env::var("PROFILE").unwrap_or_default(),
        images.source_files,
        images.unique_files,
        images.source_bytes,
        images.embedded_bytes,
        images_dedup_saved,
        images_optimized_saved,
        icons.source_files,
        icons.unique_files,
        icons.source_bytes,
        icons.embedded_bytes,
        icons_dedup_saved,
        icons_optimized_saved,
        locale_source_files,
        locale_source_bytes,
        locales_embedded,
        bloader_source_bytes,
        bloader_embedded,
        bloader_compressed_saved,
        source_total,
        embedded_total,
    );
    write_if_changed(
        &out_dir.join("resource_size_report.txt"),
        summary.as_bytes(),
    );
}

fn escape_rust_string(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\\\""),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            _ => escaped.push(character),
        }
    }
    escaped
}

#[derive(Clone, Debug)]
struct ManifestDependency {
    name: String,
    source_kind: String,
    source_url: String,
    path: Option<PathBuf>,
}

#[derive(Clone, Debug)]
struct LockPackage {
    name: String,
    version: String,
    source: Option<String>,
}

#[derive(Clone, Debug)]
struct DependencyMetadata {
    name: String,
    version: String,
    license: String,
    source_url: String,
    source_kind: String,
}

fn generate_dependency_metadata_rs() {
    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let manifest_path = manifest_dir.join("Cargo.toml");
    let lock_path = manifest_dir.join("Cargo.lock");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let out_rs = out_dir.join("dependency_metadata.rs");

    println!("cargo:rerun-if-changed={}", manifest_path.display());
    println!("cargo:rerun-if-changed={}", lock_path.display());

    let dependencies = read_manifest_dependencies(&manifest_path, &manifest_dir);
    let lock_packages = read_lock_packages(&lock_path);
    let mut metadata = dependencies
        .into_iter()
        .map(|dependency| dependency_metadata(&dependency, &lock_packages))
        .collect::<Vec<_>>();
    metadata.sort_by_key(|item| item.name.to_ascii_lowercase());

    let mut entries = String::new();
    for item in metadata {
        entries.push_str(&format!(
            "    DependencyMetadata {{ name: \"{}\", version: \"{}\", license: \"{}\", source_url: \"{}\", source_kind: \"{}\" }},\n",
            escape_rust_string(&item.name),
            escape_rust_string(&item.version),
            escape_rust_string(&item.license),
            escape_rust_string(&item.source_url),
            escape_rust_string(&item.source_kind),
        ));
    }

    fs::write(&out_rs, format!("&[\n{entries}]")).expect("write dependency metadata");
}

fn read_manifest_dependencies(
    manifest_path: &Path,
    manifest_dir: &Path,
) -> Vec<ManifestDependency> {
    let content = fs::read_to_string(manifest_path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", manifest_path.display()));
    let value = toml::from_str::<toml::Value>(&content)
        .unwrap_or_else(|error| panic!("failed to parse {}: {error}", manifest_path.display()));
    let mut dependencies = Vec::new();

    collect_manifest_dependencies(&value, "dependencies", manifest_dir, &mut dependencies);
    collect_manifest_dependencies(
        &value,
        "build-dependencies",
        manifest_dir,
        &mut dependencies,
    );
    collect_manifest_dependencies(&value, "dev-dependencies", manifest_dir, &mut dependencies);

    if let Some(targets) = value.get("target").and_then(toml::Value::as_table) {
        for target in targets.values() {
            collect_manifest_dependencies(target, "dependencies", manifest_dir, &mut dependencies);
            collect_manifest_dependencies(
                target,
                "build-dependencies",
                manifest_dir,
                &mut dependencies,
            );
            collect_manifest_dependencies(
                target,
                "dev-dependencies",
                manifest_dir,
                &mut dependencies,
            );
        }
    }

    dependencies.sort_by_key(|item| item.name.to_ascii_lowercase());
    dependencies.dedup_by(|left, right| left.name.eq_ignore_ascii_case(&right.name));
    dependencies
}

fn collect_manifest_dependencies(
    value: &toml::Value,
    key: &str,
    manifest_dir: &Path,
    dependencies: &mut Vec<ManifestDependency>,
) {
    let Some(table) = value.get(key).and_then(toml::Value::as_table) else {
        return;
    };

    for (name, dependency_value) in table {
        dependencies.push(manifest_dependency(name, dependency_value, manifest_dir));
    }
}

fn manifest_dependency(name: &str, value: &toml::Value, manifest_dir: &Path) -> ManifestDependency {
    if let toml::Value::Table(table) = value {
        if let Some(git) = table.get("git").and_then(toml::Value::as_str) {
            return ManifestDependency {
                name: name.to_string(),
                source_kind: "git".to_string(),
                source_url: clean_git_url(git),
                path: None,
            };
        }

        if let Some(path) = table.get("path").and_then(toml::Value::as_str) {
            let path = manifest_dir.join(path);
            return ManifestDependency {
                name: name.to_string(),
                source_kind: "path".to_string(),
                source_url: String::new(),
                path: Some(path),
            };
        }
    }

    ManifestDependency {
        name: name.to_string(),
        source_kind: "registry".to_string(),
        source_url: format!("https://crates.io/crates/{name}"),
        path: None,
    }
}

fn read_lock_packages(lock_path: &Path) -> BTreeMap<String, LockPackage> {
    let Ok(content) = fs::read_to_string(lock_path) else {
        return BTreeMap::new();
    };
    let Ok(value) = toml::from_str::<toml::Value>(&content) else {
        return BTreeMap::new();
    };
    let Some(packages) = value.get("package").and_then(toml::Value::as_array) else {
        return BTreeMap::new();
    };

    let mut by_name = BTreeMap::new();
    for package in packages {
        let Some(table) = package.as_table() else {
            continue;
        };
        let Some(name) = table.get("name").and_then(toml::Value::as_str) else {
            continue;
        };
        let version = table
            .get("version")
            .and_then(toml::Value::as_str)
            .unwrap_or_default()
            .to_string();
        let source = table
            .get("source")
            .and_then(toml::Value::as_str)
            .map(str::to_string);

        by_name.entry(name.to_string()).or_insert(LockPackage {
            name: name.to_string(),
            version,
            source,
        });
    }

    by_name
}

fn dependency_metadata(
    dependency: &ManifestDependency,
    lock_packages: &BTreeMap<String, LockPackage>,
) -> DependencyMetadata {
    let lock_package = lock_packages.get(&dependency.name);
    let version = lock_package
        .map(|package| package.version.clone())
        .unwrap_or_default();
    let crate_manifest = dependency_manifest_path(dependency, lock_package);
    let (license, manifest_source_url) = crate_manifest
        .as_deref()
        .map(read_package_metadata)
        .unwrap_or_else(|| (String::new(), String::new()));

    let source_url = if !manifest_source_url.is_empty() {
        manifest_source_url
    } else if !dependency.source_url.is_empty() {
        dependency.source_url.clone()
    } else if dependency.source_kind == "registry" {
        format!("https://crates.io/crates/{}", dependency.name)
    } else {
        String::new()
    };

    DependencyMetadata {
        name: dependency.name.clone(),
        version,
        license,
        source_url,
        source_kind: dependency.source_kind.clone(),
    }
}

fn dependency_manifest_path(
    dependency: &ManifestDependency,
    lock_package: Option<&LockPackage>,
) -> Option<PathBuf> {
    if let Some(path) = dependency.path.as_ref() {
        return Some(path.join("Cargo.toml"));
    }

    let lock_package = lock_package?;
    let source = lock_package.source.as_deref()?;

    if source.starts_with("registry+") {
        return cargo_registry_manifest_path(&lock_package.name, &lock_package.version);
    }

    if source.starts_with("git+") {
        return cargo_git_manifest_path(&lock_package.name, source);
    }

    None
}

fn cargo_registry_manifest_path(name: &str, version: &str) -> Option<PathBuf> {
    let cargo_home = cargo_home()?;
    let registry_src = cargo_home.join("registry").join("src");
    let entries = fs::read_dir(registry_src).ok()?;

    for entry in entries.flatten() {
        let manifest = entry
            .path()
            .join(format!("{name}-{version}"))
            .join("Cargo.toml");
        if manifest.exists() {
            return Some(manifest);
        }
    }

    None
}

fn cargo_git_manifest_path(name: &str, source: &str) -> Option<PathBuf> {
    let cargo_home = cargo_home()?;
    let query = source.split('?').nth(1).unwrap_or_default();
    let revision = query
        .split('#')
        .nth(1)
        .filter(|value| !value.is_empty())
        .or_else(|| source.split('#').nth(1).filter(|value| !value.is_empty()));
    let checkouts = cargo_home.join("git").join("checkouts");
    let entries = fs::read_dir(checkouts).ok()?;

    for entry in entries.flatten() {
        let checkout_root = entry.path();
        if let Some(revision) = revision {
            let short_revision = &revision[..revision.len().min(7)];
            let manifest = checkout_root.join(short_revision).join("Cargo.toml");
            if manifest.exists() && manifest_package_name(&manifest).as_deref() == Some(name) {
                return Some(manifest);
            }
        }

        if let Ok(revisions) = fs::read_dir(checkout_root) {
            for revision_entry in revisions.flatten() {
                let manifest = revision_entry.path().join("Cargo.toml");
                if manifest.exists() && manifest_package_name(&manifest).as_deref() == Some(name) {
                    return Some(manifest);
                }
            }
        }
    }

    None
}

fn manifest_package_name(manifest: &Path) -> Option<String> {
    let content = fs::read_to_string(manifest).ok()?;
    let value = toml::from_str::<toml::Value>(&content).ok()?;
    value
        .get("package")
        .and_then(toml::Value::as_table)
        .and_then(|package| package.get("name"))
        .and_then(toml::Value::as_str)
        .map(str::to_string)
}

fn read_package_metadata(manifest: &Path) -> (String, String) {
    println!("cargo:rerun-if-changed={}", manifest.display());

    let Ok(content) = fs::read_to_string(manifest) else {
        return (String::new(), String::new());
    };
    let Ok(value) = toml::from_str::<toml::Value>(&content) else {
        return (String::new(), String::new());
    };
    let Some(package) = value.get("package").and_then(toml::Value::as_table) else {
        return (String::new(), String::new());
    };

    let license = package
        .get("license")
        .and_then(toml::Value::as_str)
        .or_else(|| package.get("license-file").and_then(toml::Value::as_str))
        .unwrap_or_default()
        .to_string();
    let source_url = package
        .get("repository")
        .and_then(toml::Value::as_str)
        .or_else(|| package.get("homepage").and_then(toml::Value::as_str))
        .or_else(|| package.get("documentation").and_then(toml::Value::as_str))
        .map(clean_git_url)
        .unwrap_or_default();

    (license, source_url)
}

fn cargo_home() -> Option<PathBuf> {
    env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("USERPROFILE").map(|profile| PathBuf::from(profile).join(".cargo")))
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cargo")))
}

fn clean_git_url(url: &str) -> String {
    let without_prefix = url.strip_prefix("git+").unwrap_or(url);
    without_prefix
        .split(['?', '#'])
        .next()
        .unwrap_or(without_prefix)
        .to_string()
}

fn contains_cik_guid(bytes: &[u8], expected_guid_bytes: &[u8]) -> bool {
    bytes
        .windows(expected_guid_bytes.len())
        .position(|window| window == expected_guid_bytes)
        .map_or(false, |start_index| {
            start_index + CIK_MIN_BYTES <= bytes.len()
        })
}

fn contains_utf8_replacement_bytes(bytes: &[u8]) -> bool {
    bytes
        .windows(UTF8_REPLACEMENT_BYTES.len())
        .any(|window| window == UTF8_REPLACEMENT_BYTES)
}

fn validate_cik_bytes(
    source_name: &str,
    bytes: &[u8],
    expected_guid_bytes: &[u8],
) -> Result<(), String> {
    if bytes.len() < CIK_MIN_BYTES {
        return Err(format!(
            "{source_name} 长度不足: {} bytes，至少需要 {CIK_MIN_BYTES} bytes",
            bytes.len()
        ));
    }

    if contains_cik_guid(bytes, expected_guid_bytes) {
        return Ok(());
    }

    if contains_utf8_replacement_bytes(bytes) {
        return Err(format!(
            "{source_name} 包含 UTF-8 替换字节 EF BF BD，密钥文件可能被按文本保存而损坏"
        ));
    }

    if let Ok(text) = std::str::from_utf8(bytes) {
        let clean_hex = text
            .chars()
            .filter(|character| character.is_ascii_hexdigit())
            .collect::<String>();

        if clean_hex.len() >= CIK_MIN_BYTES * 2 {
            let even_length = clean_hex.len() - clean_hex.len() % 2;
            if let Ok(decoded_bytes) = hex::decode(&clean_hex[..even_length]) {
                if contains_cik_guid(&decoded_bytes, expected_guid_bytes) {
                    return Ok(());
                }
            }
        }
    }

    Err(format!("{source_name} 与预期 CIK GUID 不匹配"))
}

fn load_key_hex(
    env_name: &str,
    local_path: &Path,
    expected_guid_bytes_hex: &str,
) -> Result<String, String> {
    println!("cargo:rerun-if-env-changed={}", env_name);
    let expected_guid_bytes = hex::decode(expected_guid_bytes_hex)
        .map_err(|error| format!("内部 CIK GUID 常量无效: {error}"))?;

    if let Ok(env_hex) = env::var(env_name) {
        let env_hex = env_hex.trim();
        if env_hex.is_empty() {
            return Err(format!("{env_name} 已设置但为空"));
        }

        let env_bytes = hex::decode(env_hex)
            .map_err(|error| format!("{env_name} 不是有效的十六进制密钥: {error}"))?;
        validate_cik_bytes(env_name, &env_bytes, &expected_guid_bytes)?;
        return Ok(hex::encode(env_bytes));
    }

    println!("cargo:rerun-if-changed={}", local_path.display());
    let local_bytes = fs::read(local_path)
        .map_err(|error| format!("无法读取 {}: {error}", local_path.display()))?;

    validate_cik_bytes(
        &format!("本地密钥文件 {}", local_path.display()),
        &local_bytes,
        &expected_guid_bytes,
    )?;
    Ok(hex::encode(local_bytes))
}

fn main() {
    build::vibrant::compile();
    let build_version = resolve_build_version();
    let build_channel = resolve_build_channel(&build_version);
    println!("cargo:rerun-if-env-changed=BMCBL_BUILD_VERSION");
    println!("cargo:rerun-if-env-changed=BMCBL_BUILD_CHANNEL");
    println!("cargo:rustc-env=BMCBL_BUILD_VERSION={build_version}");
    println!("cargo:rustc-env=BMCBL_BUILD_CHANNEL={build_channel}");

    #[cfg(windows)]
    compile_windows_resources();

    let (image_report, icon_report) = generate_asset_bundles_rs();
    build::entity_avatar::generate();
    let bloader_embedded = generate_embedded_bloader();
    let _bloader_crash_logger_embedded = generate_embedded_bloader_crash_logger();

    generate_dependency_metadata_rs();

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let catalog_root = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .join("crates/bedrock-world/data/block-catalog");
    let mut catalog = format!("pub const INDEX: &str = include_str!({:?});\n",
        catalog_root.join("index.json"));
    for (folder, name) in [("manifests", "MANIFESTS"), ("objects", "OBJECTS")] {
        let path = catalog_root.join(folder);
        println!("cargo:rerun-if-changed={}", path.display());
        let mut files = fs::read_dir(&path).expect("block catalog directory")
            .map(|entry| entry.expect("catalog file").path()).filter(|file| file.extension().is_some_and(|ext| ext == "bin"))
            .collect::<Vec<_>>();
        files.sort();
        catalog.push_str(&format!("pub const {name}: &[(&str, &[u8])] = &[\n"));
        for file in files {
            catalog.push_str(&format!("({:?}, include_bytes!({:?})),\n",
                file.file_stem().unwrap().to_str().unwrap(), file));
        }
        catalog.push_str("];\n");
    }
    println!("cargo:rerun-if-changed={}", catalog_root.join("index.json").display());
    fs::write(out_dir.join("editor_block_catalog.rs"), catalog).expect("embed persisted block catalog");
    let dest_path = out_dir.join("secrets.rs");

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let target_os = env::var("CARGO_CFG_TARGET_OS").expect("Cargo target OS");
    build::locales::generate(&manifest_dir, &out_dir, &target_os)
        .expect("failed to pack embedded language files");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        build::linux_desktop::generate(&manifest_dir, &out_dir)
            .expect("failed to compile Linux desktop icons");
    }
    write_resource_size_report(ResourceSizeReport {
        out_dir: &out_dir,
        manifest_dir: &manifest_dir,
        images: &image_report,
        icons: &icon_report,
        bloader_embedded,
    });
    let key_dir = manifest_dir
        .join("src")
        .join("core")
        .join("minecraft")
        .join("gdk")
        .join("Cik");
    let release_key_path = key_dir.join("bdb9e791-c97c-3734-e1a8-bc602552df06.cik");
    let preview_key_path = key_dir.join("1f49d63f-8bf5-1f8d-ed7e-dbd89477dad9.cik");

    let release_code = load_key_hex(
        "GDK_RELEASE_KEY",
        &release_key_path,
        RELEASE_CIK_GUID_BYTES_LE_HEX,
    )
    .ok();
    let preview_code = load_key_hex(
        "GDK_PREVIEW_KEY",
        &preview_key_path,
        PREVIEW_CIK_GUID_BYTES_LE_HEX,
    )
    .ok();

    let secrets_content = format!(
        r#"
pub const RELEASE_KEY_HEX: Option<&'static str> = {};
pub const PREVIEW_KEY_HEX: Option<&'static str> = {};
"#,
        release_code.map_or("None".to_string(), |v| format!("Some(\"{v}\")")),
        preview_code.map_or("None".to_string(), |v| format!("Some(\"{v}\")")),
    );

    fs::write(&dest_path, secrets_content).expect("write secrets.rs");

    let output = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output();

    match output {
        Ok(out) if out.status.success() => {
            let git_hash = String::from_utf8(out.stdout).unwrap();
            println!("cargo:rustc-env=GIT_COMMIT_HASH={}", git_hash.trim());
        }
        _ => {
            println!("cargo:rustc-env=GIT_COMMIT_HASH=unknown");
        }
    }

    let build_time = chrono::Utc::now().to_rfc3339();
    println!("cargo:rustc-env=BUILD_TIME={}", build_time);
}
