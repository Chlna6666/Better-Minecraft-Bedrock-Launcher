//! Metadata-only probes for the display dependencies of Manage assets.
use super::super::state::{ManageAssetEntry, ManageScreenshotEntry};
use super::Kind;
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read as _};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

const MOD_MANIFESTS: [&str; 4] = [
    "bloader.json",
    ".bloader.json",
    "manifest.json",
    ".manifest.json",
];
const SKIN_ICONS: [&str; 3] = ["pack_icon.png", "pack_icon.jpg", "pack_icon.jpeg"];
const MANIFEST_LIMIT: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::ui::views::manage) enum FileStamp {
    Missing,
    Present {
        directory: bool,
        len: u64,
        modified: Option<SystemTime>,
        created: Option<SystemTime>,
        #[cfg(unix)]
        identity: (u64, u64, i64, i64),
    },
}

impl FileStamp {
    pub(in crate::ui::views::manage) fn read(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        match fs::metadata(path) {
            Ok(metadata) => Ok(Self::Present {
                directory: metadata.is_dir(),
                len: metadata.len(),
                modified: metadata.modified().ok(),
                created: metadata.created().ok(),
                #[cfg(unix)]
                identity: (
                    metadata.dev(),
                    metadata.ino(),
                    metadata.ctime(),
                    metadata.ctime_nsec(),
                ),
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::Missing),
            Err(error) => Err(error),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Scan {
    Lang(PathBuf),
    LooseSkins(PathBuf),
    Animations(PathBuf),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TrackedFile {
    path: PathBuf,
    image: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::ui::views::manage) struct AssetRevision {
    fixed: Arc<[TrackedFile]>,
    dirs: Arc<[Scan]>,
    stamps: Arc<[(TrackedFile, FileStamp)]>,
}

#[derive(Default)]
struct Plan {
    files: BTreeMap<PathBuf, bool>,
    dirs: Vec<Scan>,
}

impl Plan {
    fn add(&mut self, path: PathBuf, image: bool) {
        self.files
            .entry(path)
            .and_modify(|existing| *existing |= image)
            .or_insert(image);
    }

    fn named(&mut self, folder: &Path, name: &str, image: bool) {
        self.add(folder.join(name), image);
    }

    fn lang(&mut self, folder: &Path, directories: &[&str]) {
        self.dirs
            .extend(directories.iter().map(|name| Scan::Lang(folder.join(name))));
    }

    fn finish(mut self) -> io::Result<AssetRevision> {
        self.dirs.sort_unstable();
        self.dirs.dedup();
        sample(
            self.files
                .into_iter()
                .map(|(path, image)| TrackedFile { path, image })
                .collect::<Vec<_>>()
                .into(),
            self.dirs.into(),
        )
    }
}

fn extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| extensions.iter().any(|ext| value.eq_ignore_ascii_case(ext)))
}

fn loose_skin(path: &Path) -> bool {
    extension(path, &["png"])
        && path
            .file_stem()
            .and_then(|value| value.to_str())
            .is_some_and(|name| {
                let stem = name.to_ascii_lowercase();
                stem != "pack_icon" && !stem.contains("cape")
            })
}

fn sample(fixed: Arc<[TrackedFile]>, dirs: Arc<[Scan]>) -> io::Result<AssetRevision> {
    let mut files = fixed
        .iter()
        .map(|file| (file.path.clone(), file.image))
        .collect::<BTreeMap<_, _>>();
    for scan in dirs.iter() {
        let (directory, image) = match scan {
            Scan::Lang(path) => (path, false),
            Scan::LooseSkins(path) => (path, true),
            Scan::Animations(path) => {
                animation_files(path, &mut files)?;
                continue;
            }
        };
        files.entry(directory.clone()).or_insert(false);
        let entries = match fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            // Existing but non-directory paths are handled by their own stamp.
            Err(error) if error.kind() == io::ErrorKind::NotADirectory => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let included = match scan {
                Scan::Lang(_) => extension(&path, &["lang"]),
                Scan::LooseSkins(_) => loose_skin(&path),
                Scan::Animations(_) => false,
            };
            if included {
                match fs::metadata(&path) {
                    Ok(metadata) if metadata.is_file() => {
                        files
                            .entry(path)
                            .and_modify(|v| *v |= image)
                            .or_insert(image);
                    }
                    Ok(_) => (),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                    Err(error) => return Err(error),
                }
            }
        }
    }
    let stamps = files
        .into_iter()
        .map(|(path, image)| {
            let stamp = FileStamp::read(&path)?;
            Ok((TrackedFile { path, image }, stamp))
        })
        .collect::<io::Result<Vec<_>>>()?
        .into();
    Ok(AssetRevision {
        fixed,
        dirs,
        stamps,
    })
}

// The pose reader searches only this dedicated metadata directory, with a
// depth/entry bound. Mirror that bound, never traverse the whole skin pack.
fn animation_files(root: &Path, files: &mut BTreeMap<PathBuf, bool>) -> io::Result<()> {
    let mut dirs = vec![(root.to_owned(), 0)];
    let mut seen = 0;
    while let Some((dir, depth)) = dirs.pop() {
        files.entry(dir.clone()).or_insert(false);
        let metadata = match fs::symlink_metadata(&dir) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        if !metadata.file_type().is_dir() {
            continue;
        }
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        for entry in entries {
            let entry = entry?;
            seen += 1;
            if seen > 2048 {
                return Ok(());
            }
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_dir() && depth < 4 {
                dirs.push((path, depth + 1));
            } else if kind.is_file() && extension(&path, &["json"]) {
                files.entry(path).or_insert(false);
            }
        }
    }
    Ok(())
}

impl AssetRevision {
    /// Revisit already discovered dependency paths using metadata only. The
    /// content reader rebuilds a plan on manifest changes.
    pub(in crate::ui::views::manage) fn resample(&self) -> io::Result<Self> {
        sample(self.fixed.clone(), self.dirs.clone())
    }

    pub(in crate::ui::views::manage) fn images(&self) -> impl Iterator<Item = (&Path, &FileStamp)> {
        self.stamps
            .iter()
            .filter_map(|(file, stamp)| file.image.then_some((file.path.as_path(), stamp)))
    }

    pub(in crate::ui::views::manage) fn files(&self) -> impl Iterator<Item = (&Path, &FileStamp)> {
        self.stamps
            .iter()
            .map(|(file, stamp)| (file.path.as_path(), stamp))
    }

    /// Includes missing dependencies and directories with dynamic membership.
    pub(in crate::ui::views::manage) fn watch_paths(&self) -> impl Iterator<Item = &Path> {
        self.files().map(|(path, _)| path)
    }
}

// The initial plan may inspect only the two bounded manifests needed to know
// which source files exist (including declared paths that are currently missing).
// Steady-state sampling never reads declaration contents, texture bytes or DB.
fn declaration(path: &Path, skin: bool) -> io::Result<Option<serde_json::Value>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if !metadata.file_type().is_file() || metadata.len() > MANIFEST_LIMIT {
        return Ok(None);
    }
    let mut data = Vec::new();
    fs::File::open(path)?
        .take(MANIFEST_LIMIT + 1)
        .read_to_end(&mut data)?;
    if data.len() as u64 > MANIFEST_LIMIT {
        return Ok(None);
    }
    let raw = String::from_utf8_lossy(&data);
    Ok(if skin {
        crate::core::minecraft::skin_packs::parse_geometry(&raw).ok()
    } else {
        serde_json::from_slice(&data).ok()
    })
}

fn relative_member(root: &Path, name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains(':') {
        return None;
    }
    let normalized = name.replace('\\', "/");
    let relative = Path::new(&normalized);
    if relative
        .components()
        .any(|part| !matches!(part, Component::Normal(_)))
    {
        return None;
    }
    let mut path = root.to_path_buf();
    // Do not register a manifest-declared member outside the pack through
    // a symlink. Missing descendants can still be watched by their parent.
    for component in relative.components() {
        path.push(component.as_os_str());
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => return None,
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(_) => return None,
        }
    }
    Some(path)
}

fn pack_plan(plan: &mut Plan, root: &Path, kind: Kind) -> io::Result<()> {
    plan.add(root.to_path_buf(), false);
    match kind {
        Kind::ResourcePack | Kind::BehaviorPack => {
            plan.named(root, "manifest.json", false);
            plan.named(root, "pack_icon.png", true);
            plan.lang(root, &["texts", "text", "lang"]);
        }
        Kind::SkinPack => {
            for name in SKIN_ICONS {
                plan.named(root, name, true);
            }
            for name in [
                "manifest.json",
                "skins.json",
                "geometry.json",
                "__brarchive/animations.brarchive",
            ] {
                plan.named(root, name, false);
            }
            plan.lang(root, &["texts", "text", "lang"]);
            let definitions = declaration(&root.join("skins.json"), true)?;
            if let Some(skins) = definitions
                .as_ref()
                .and_then(|json| json.get("skins"))
                .and_then(serde_json::Value::as_array)
                .filter(|skins| !skins.is_empty())
            {
                if skins.iter().any(|skin| {
                    skin.get("animations")
                        .and_then(|animations| animations.get("humanoid_base_pose"))
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|id| id.len() <= 256 && id.starts_with("animation."))
                }) {
                    plan.dirs.push(Scan::Animations(root.join("animations")));
                }
                for skin in skins {
                    if let Some(path) = skin
                        .get("texture")
                        .and_then(serde_json::Value::as_str)
                        .and_then(|name| relative_member(root, name))
                    {
                        plan.add(path, true);
                    }
                }
            } else {
                plan.dirs.push(Scan::LooseSkins(root.to_path_buf()));
            }
        }
        Kind::Cape if fs::metadata(root)?.is_dir() => {
            plan.named(root, "manifest.json", false);
            plan.named(root, "cape.json", false);
            plan.named(root, "pack_icon.png", true);
            plan.lang(root, &["texts"]);
            let definitions = declaration(&root.join("cape.json"), false)?;
            if let Some(capes) = definitions
                .as_ref()
                .and_then(|json| json.get("capes"))
                .and_then(serde_json::Value::as_array)
            {
                for cape in capes.iter().take(64) {
                    for (field, image) in [
                        ("texture", true),
                        ("elytra", true),
                        ("icon", true),
                        ("persona_zip", false),
                    ] {
                        if let Some(path) = cape
                            .get(field)
                            .and_then(serde_json::Value::as_str)
                            .and_then(|name| relative_member(root, name))
                        {
                            plan.add(path, image);
                        }
                    }
                }
            }
        }
        // An archive is a single source; monitor its filesystem revision.
        Kind::Cape => (),
        Kind::Mod => {
            for manifest in MOD_MANIFESTS {
                plan.named(root, manifest, false);
            }
        }
        _ => (),
    }
    Ok(())
}

fn add_member_within_root(plan: &mut Plan, root: &Path, path: &Path, image: bool) {
    if let Ok(relative) = path.strip_prefix(root) {
        let mut parts = Vec::new();
        for part in relative.components() {
            let Component::Normal(part) = part else {
                return;
            };
            let Some(part) = part.to_str() else { return };
            parts.push(part);
        }
        if let Some(path) = relative_member(root, &parts.join("/")) {
            plan.add(path, image);
        }
    }
}

pub(in crate::ui::views::manage) fn read(
    entry: &ManageAssetEntry,
    kind: Kind,
) -> io::Result<AssetRevision> {
    let mut plan = Plan::default();
    let root = if kind == Kind::Mod {
        Path::new(entry.open_path.as_ref())
    } else {
        Path::new(entry.file_path.as_ref())
    };
    pack_plan(&mut plan, root, kind)?;
    if kind == Kind::Mod {
        add_member_within_root(&mut plan, root, Path::new(entry.file_path.as_ref()), false);
    }
    if let Some(path) = entry.icon_path.as_ref() {
        plan.add(PathBuf::from(path.as_ref()), true);
    }
    if let Some(path) = entry.first_skin_full_texture_path.as_ref() {
        add_member_within_root(&mut plan, root, Path::new(path.as_ref()), true);
    }
    if let Some(skins) = entry.skin_previews.as_deref() {
        for skin in skins {
            add_member_within_root(
                &mut plan,
                root,
                Path::new(skin.full_texture_path.as_ref()),
                true,
            );
            if skin.base_pose_animation.is_some() {
                plan.dirs.push(Scan::Animations(root.join("animations")));
            }
            if let Some(path) = skin.preview_path.as_ref() {
                plan.add(PathBuf::from(path.as_ref()), true);
            }
            if let Some(path) = skin.geometry_path.as_ref() {
                add_member_within_root(&mut plan, root, Path::new(path.as_ref()), false);
            }
        }
    }
    if let Some(capes) = entry.cape_previews.as_deref() {
        for cape in capes {
            plan.add(PathBuf::from(cape.texture_path.as_ref()), true);
            plan.add(PathBuf::from(cape.preview_path.as_ref()), true);
            if let Some(path) = cape.elytra_texture_path.as_ref() {
                plan.add(PathBuf::from(path.as_ref()), true);
            }
        }
    }
    plan.finish()
}

pub(in crate::ui::views::manage) fn read_screenshot(
    entry: &ManageScreenshotEntry,
) -> io::Result<AssetRevision> {
    screenshot(Path::new(entry.image_path.as_ref()))
}

fn screenshot(image: &Path) -> io::Result<AssetRevision> {
    let mut plan = Plan::default();
    plan.add(image.to_path_buf(), true);
    plan.add(image.with_extension("json"), false);
    plan.add(image.with_extension("mc"), false);
    plan.finish()
}

/// A lightweight scope (for example the selected account's server list or
/// the Lip registration index) tracks even files that do not exist yet.
pub(in crate::ui::views::manage) fn read_scope(paths: &[PathBuf]) -> io::Result<AssetRevision> {
    let mut plan = Plan::default();
    for path in paths {
        plan.add(path.clone(), false);
    }
    plan.finish()
}

/// A candidate that can be parsed by the corresponding content reader.
pub(in crate::ui::views::manage) fn candidate(path: &Path, kind: Kind) -> bool {
    match kind {
        Kind::Mod => path.is_dir() && MOD_MANIFESTS.iter().any(|name| path.join(name).is_file()),
        Kind::ResourcePack | Kind::BehaviorPack | Kind::SkinPack => {
            path.is_dir() && path.join("manifest.json").is_file()
        }
        Kind::Cape => {
            (path.is_dir()
                && path.join("manifest.json").is_file()
                && path.join("cape.json").is_file())
                || (path.is_file() && extension(path, &["zip", "mccapes"]))
        }
        Kind::Screenshot => path.is_file() && extension(path, &["jpeg", "jpg", "png"]),
        _ => false,
    }
}

/// Remember rejected candidates without reading their manifests. A new or
/// rewritten descriptor permits another discovery attempt.
pub(in crate::ui::views::manage) fn candidate_revision(
    path: &Path,
    kind: Kind,
) -> Option<AssetRevision> {
    if !candidate(path, kind) {
        return None;
    }
    let mut plan = Plan::default();
    plan.add(path.to_path_buf(), false);
    match kind {
        Kind::ResourcePack | Kind::BehaviorPack | Kind::SkinPack => {
            plan.named(path, "manifest.json", false);
            if kind == Kind::SkinPack {
                plan.named(path, "skins.json", false);
            }
        }
        Kind::Cape if path.is_dir() => {
            plan.named(path, "manifest.json", false);
            plan.named(path, "cape.json", false);
            plan.named(path, "pack_icon.png", true);
        }
        Kind::Mod => {
            for name in MOD_MANIFESTS {
                plan.named(path, name, false);
            }
        }
        Kind::Screenshot => return screenshot(path).ok(),
        _ => (),
    }
    plan.finish().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn revise(root: &Path, kind: Kind) -> AssetRevision {
        let mut plan = Plan::default();
        pack_plan(&mut plan, root, kind).unwrap();
        plan.finish().unwrap()
    }

    #[test]
    fn resource_revision_checks_language_and_icon_not_nested_game_assets() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("textures")).unwrap();
        fs::create_dir(root.join("texts")).unwrap();
        fs::write(root.join("manifest.json"), "{}").unwrap();
        let baseline = revise(root, Kind::ResourcePack);
        fs::write(root.join("textures/unrelated.png"), b"unrelated").unwrap();
        assert_eq!(baseline, baseline.resample().unwrap());
        fs::write(root.join("texts/en_US.lang"), b"pack.name=New").unwrap();
        assert_ne!(baseline, baseline.resample().unwrap());
        let before_icon = revise(root, Kind::ResourcePack);
        let icon = root.join("pack_icon.png");
        fs::write(&icon, b"new image").unwrap();
        let changed = before_icon.resample().unwrap();
        assert_ne!(before_icon, changed);
        assert!(
            changed
                .images()
                .any(|(path, stamp)| path == icon && *stamp != FileStamp::Missing)
        );
    }

    #[test]
    fn declared_missing_nested_skin_texture_is_monitored() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("textures")).unwrap();
        fs::write(root.join("manifest.json"), "{}").unwrap();
        fs::write(
            root.join("skins.json"),
            r#"{"skins":[{"texture":"textures/new.png"}]}"#,
        )
        .unwrap();
        let baseline = revise(root, Kind::SkinPack);
        let texture = root.join("textures/new.png");
        assert!(
            baseline
                .images()
                .any(|(path, stamp)| path == texture && *stamp == FileStamp::Missing)
        );
        fs::write(&texture, b"image").unwrap();
        assert_ne!(baseline, baseline.resample().unwrap());
    }

    #[test]
    fn skin_base_pose_tracks_bounded_animation_metadata_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("animations/nested")).unwrap();
        fs::write(root.join("manifest.json"), "{}").unwrap();
        fs::write(
            root.join("skins.json"),
            r#"{"skins":[{"texture":"skin.png","animations":{"humanoid_base_pose":"animation.example"}}]}"#,
        ).unwrap();
        let clip = root.join("animations/nested/pose.json");
        fs::write(&clip, b"{}").unwrap();
        let baseline = revise(root, Kind::SkinPack);
        assert!(baseline.watch_paths().any(|path| path == clip));
        fs::write(&clip, b"new animation").unwrap();
        assert_ne!(baseline, baseline.resample().unwrap());
    }

    #[test]
    fn cape_revision_checks_original_nested_members() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("textures")).unwrap();
        fs::write(root.join("manifest.json"), "{}").unwrap();
        fs::write(root.join("cape.json"), r#"{"capes":[{"texture":"textures/cape.png","elytra":"textures/elytra.png","icon":"../escape.png"}]}"#).unwrap();
        let cape = root.join("textures/cape.png");
        fs::write(&cape, b"old").unwrap();
        let baseline = revise(root, Kind::Cape);
        assert!(
            !baseline
                .images()
                .any(|(path, _)| path.ends_with("escape.png"))
        );
        fs::write(&cape, b"replacement").unwrap();
        assert_ne!(baseline, baseline.resample().unwrap());
    }

    #[test]
    fn candidate_ignores_empty_pack_and_screenshot_sidecars() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        assert!(!candidate(root, Kind::SkinPack));
        fs::write(root.join("manifest.json"), "{}").unwrap();
        assert!(candidate(root, Kind::SkinPack));
        assert!(!candidate(root, Kind::Cape));
        fs::write(root.join("cape.json"), "{}").unwrap();
        assert!(candidate(root, Kind::Cape));
        let image = root.join("test.jpg");
        fs::write(&image, b"image").unwrap();
        assert!(candidate(&image, Kind::Screenshot));
        let baseline = screenshot(&image).unwrap();
        let sidecar = root.join("test.json");
        fs::write(&sidecar, b"{}").unwrap();
        assert!(!candidate(&sidecar, Kind::Screenshot));
        assert_ne!(baseline, baseline.resample().unwrap());
    }

    #[test]
    fn rejected_candidate_and_missing_scope_revisions_are_refreshable() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let manifest = root.join("manifest.json");
        fs::write(&manifest, b"malformed").unwrap();
        let candidate = candidate_revision(root, Kind::ResourcePack).unwrap();
        fs::write(&manifest, b"fixed manifest").unwrap();
        assert_ne!(
            candidate,
            candidate_revision(root, Kind::ResourcePack).unwrap()
        );

        let server_list = root.join("minecraftpe/external_servers.txt");
        let scope = read_scope(&[server_list.clone()]).unwrap();
        assert!(scope.watch_paths().any(|path| path == server_list));
        assert!(
            scope
                .files()
                .any(|(path, stamp)| { path == server_list && *stamp == FileStamp::Missing })
        );
        fs::create_dir_all(server_list.parent().unwrap()).unwrap();
        fs::write(server_list, b"server").unwrap();
        assert_ne!(scope, scope.resample().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn declared_source_cannot_register_external_symlink_target() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("skin");
        let external = tmp.path().join("external");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir(&external).unwrap();
        std::os::unix::fs::symlink(&external, root.join("textures")).unwrap();
        fs::write(root.join("manifest.json"), "{}").unwrap();
        fs::write(
            root.join("skins.json"),
            r#"{"skins":[{"texture":"textures/outside.png"}]}"#,
        )
        .unwrap();
        let baseline = revise(&root, Kind::SkinPack);
        assert!(
            !baseline
                .watch_paths()
                .any(|path| path.ends_with("outside.png"))
        );
    }

    #[test]
    fn mod_candidate_detects_atomic_enable_disable_rename() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let manifest = root.join("bloader.json");
        fs::write(&manifest, "{}").unwrap();
        assert!(candidate(root, Kind::Mod));
        let baseline = revise(root, Kind::Mod);
        fs::rename(manifest, root.join(".bloader.json")).unwrap();
        assert!(candidate(root, Kind::Mod));
        assert_ne!(baseline, baseline.resample().unwrap());
    }

    #[test]
    fn declared_mod_binary_cannot_track_an_external_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("mod");
        fs::create_dir_all(&root).unwrap();
        let external = tmp.path().join("external.dll");
        fs::write(&external, b"not a tracked mod member").unwrap();
        let mut plan = Plan::default();
        add_member_within_root(&mut plan, &root, &external, false);
        assert!(plan.finish().unwrap().files().next().is_none());
    }
}
