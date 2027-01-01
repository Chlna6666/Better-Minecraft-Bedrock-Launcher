//! Version-scoped material directory. Build once on the world worker, share by Arc,
//! and only decode a selected block's variants. Never infer a block ID from a texture filename.
use bedrock_block_model::resource_pack;
use bedrock_world::block::palettes::{
    RuntimePaletteState, RuntimePaletteValue, runtime_palette_for,
};
use bedrock_world::version::LevelVersion;
use bedrock_world::{BlockState, NbtTag};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
};

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/editor_block_catalog.rs"));
}

#[derive(Debug)]
enum Source {
    /// Genuine saved NBT states, including the game's captured default.
    Persisted {
        bytes: &'static [u8],
        default: usize,
        version: i32,
    },
    /// Explicitly observed variants; this registry has no recorded default.
    Runtime(Vec<&'static RuntimePaletteState>),
    /// A simple custom block declared by an enabled, matching behavior pack.
    Declared(BlockState),
    /// Declared, but exact state is not proven (such as injected placement traits).
    Unverified,
    // Directory-only item from the game catalog or enabled behavior pack.
    Item,
}

#[derive(Debug)]
pub(super) struct Entry {
    pub id: String,
    pub label: String,
    pub english: String,
    source: Source,
    searchable: String,
    label_key: String,
}

impl Entry {
    pub fn available(&self) -> bool {
        !matches!(self.source, Source::Unverified|Source::Item)
    }
    pub fn is_item(&self)->bool {matches!(self.source,Source::Item)}
    pub fn origin(&self) -> &'static str {
        match &self.source {
            Source::Persisted { .. } => "MapViewer.material.origin_persisted",
            Source::Runtime(_) => "MapViewer.material.origin_runtime",
            Source::Declared(_) => "MapViewer.material.origin_custom",
            Source::Unverified => "MapViewer.material.origin_unverified",
            Source::Item => "MapViewer.material.item_only",
        }
    }
    /// Resolve only this material. Runtime ordering is deterministic but is
    /// NOT asserted to be the default; the concrete variant is shown before use.
    pub fn variants(&self) -> Vec<BlockState> {
        match &self.source {
            Source::Persisted {
                bytes,
                default,
                version,
            } => {
                let mut states = decode_states(bytes, &self.id, *version).unwrap_or_default();
                if *default < states.len() {
                    states.swap(0, *default);
                } else {
                    states.clear();
                }
                states
            }
            Source::Runtime(states) => states
                .iter()
                .filter_map(|state| {
                    let states = state
                        .states()
                        .iter()
                        .map(|(key, value)| {
                            Some((
                                key.clone(),
                                match value {
                                    RuntimePaletteValue::Byte(x) => {
                                        NbtTag::Byte(i8::try_from(*x).ok()?)
                                    }
                                    RuntimePaletteValue::Short(x) => {
                                        NbtTag::Short(i16::try_from(*x).ok()?)
                                    }
                                    RuntimePaletteValue::Int(x) => NbtTag::Int(*x),
                                    RuntimePaletteValue::Long(x) => NbtTag::Long(*x),
                                    RuntimePaletteValue::String(x) => NbtTag::String(x.clone()),
                                },
                            ))
                        })
                        .collect::<Option<BTreeMap<_, _>>>()?;
                    Some(BlockState {
                        name: state.name().into(),
                        states,
                        version: Some(state.storage_version()),
                    })
                })
                .collect(),
            Source::Declared(state) => vec![state.clone()],
            Source::Unverified | Source::Item => vec![],
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct BlockCatalog {
    pub version: String,
    pub coverage: String,
    pub vanilla_count: usize,
    pub entries: Vec<Entry>,
}

pub(super) fn valid_id(id: &str) -> bool {
    id.split_once(':').is_some_and(|(ns, name)| {
        !ns.is_empty()
            && !name.is_empty()
            && ns.bytes().all(|c| {
                c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.' | b'-')
            })
            && name.bytes().all(|c| {
                c.is_ascii_lowercase()
                    || c.is_ascii_digit()
                    || matches!(c, b'_' | b'.' | b'-' | b'/')
            })
    })
}
fn normalize_id(id: &str) -> Option<String> {
    let id = if id.contains(':') {
        id.into()
    } else {
        format!("minecraft:{id}")
    };
    valid_id(&id).then_some(id)
}
fn version_parts(value: &str) -> Option<Vec<u32>> {
    let parts = value
        .split('.')
        .map(str::parse)
        .collect::<Result<Vec<u32>, _>>()
        .ok()?;
    (parts.len() >= 3 && parts[0] == 1).then_some(parts)
}
fn installed_version(packages: &[PathBuf]) -> Option<Vec<u32>> {
    for path in packages {
        use crate::core::minecraft::appx::utils::{
            find_any_game_executable, find_manifest_path, read_executable_product_version,
            read_identity_file,
        };
        if let Some(version) = find_any_game_executable(path)
            .and_then(|exe| read_executable_product_version(&exe).ok().flatten())
            .and_then(|text| version_parts(&text))
        {
            return Some(version);
        }
        if let Some(mut version) = find_manifest_path(path)
            .ok()
            .flatten()
            .and_then(|file| read_identity_file(&file).ok())
            .and_then(|(_, version)| version_parts(&version))
        {
            // Microsoft's store identity packs patch/build into the third component.
            if version[2] >= 1000 {
                let patch = version[2];
                version[2] = patch / 100;
                version.truncate(3);
                version.push(patch % 100);
            }
            return Some(version);
        }
    }
    None
}
fn world_version(path: &Path) -> Option<Vec<u32>> {
    let level = bedrock_world::level::read(&path.join("level.dat")).ok()?;
    LevelVersion::detect(&level)
        .ok()?
        .last_opened_with?
        .components()
        .iter()
        .map(|v| u32::try_from(*v).ok())
        .collect()
}
fn matching_language_packages(packages: &[PathBuf], version: &[u32]) -> Vec<PathBuf> {
    let same = |candidate: &[PathBuf]| {
        installed_version(candidate).is_some_and(|installed| installed.get(..3) == version.get(..3))
    };
    if same(packages) {
        return packages.to_vec();
    }
    let release = dotted(&version[..3]);
    let full = dotted(&version[..version.len().min(4)]);
    // Common installed folder names are only candidates. Verify PE/manifest
    // version before reading localized text from a sibling installation.
    for parent in packages.iter().filter_map(|path| path.parent()) {
        for label in [
            &release[..],
            release.strip_prefix("1.").unwrap_or(&release),
            &full[..],
            full.strip_prefix("1.").unwrap_or(&full),
        ] {
            let path = parent.join(label);
            if path.is_dir() && same(std::slice::from_ref(&path)) {
                return vec![path];
            }
        }
    }
    Vec::new()
}
fn dotted(parts: &[u32]) -> String {
    parts
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(".")
}
fn lookup_file(files: &[(&'static str, &'static [u8])], id: &str) -> Option<&'static [u8]> {
    let index = files.binary_search_by_key(&id, |(name, _)| *name).ok()?;
    Some(files[index].1)
}
fn persisted_sources(version: &str) -> Option<BTreeMap<String, Source>> {
    let index: Value = serde_json::from_str(embedded::INDEX).ok()?;
    let entry = index["versions"].get(version)?;
    let storage = i32::try_from(entry["storage_version"].as_i64()?).ok()?;
    let packed = lookup_file(embedded::MANIFESTS, entry["manifest"].as_str()?)?;
    let manifest = zstd::stream::decode_all(packed).expect("decompress embedded block manifest");
    let mut reader = Reader(&manifest);
    if reader.take(8)? != b"BMCBLP01" {
        return None;
    }
    let count = reader.var()?;
    if count != usize::try_from(entry["blocks"].as_u64()?).ok()? {
        return None;
    }
    let mut result = BTreeMap::new();
    for _ in 0..count {
        let id = reader.text()?;
        let hash = u128::from_le_bytes(reader.take(16)?.try_into().ok()?);
        let bytes = lookup_file(embedded::OBJECTS, &format!("{hash:032x}"))?;
        let default = reader.var()?;
        if !valid_id(id)
            || result
                .insert(
                    id.to_owned(),
                    Source::Persisted {
                        bytes,
                        default,
                        version: storage,
                    },
                )
                .is_some()
        {
            return None;
        }
    }
    reader.0.is_empty().then_some(result)
}

impl BlockCatalog {
    /// Share the same directory between 2D and 3D windows. The lock is only
    /// taken by background jobs; weak values release when the last editor closes.
    pub fn shared(world: &Path, packages: &[PathBuf]) -> Arc<Self> {
        type Key = (PathBuf, Vec<PathBuf>);
        static CACHE: OnceLock<Mutex<BTreeMap<Key, Weak<BlockCatalog>>>> = OnceLock::new();
        let key = (
            world.canonicalize().unwrap_or_else(|_| world.to_owned()),
            packages.to_vec(),
        );
        let mut catalog = CACHE
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = catalog.get(&key).and_then(Weak::upgrade) {
            return existing;
        }
        catalog.retain(|_, value| value.strong_count() > 0);
        let result = Arc::new(Self::load(world, packages));
        catalog.insert(key, Arc::downgrade(&result));
        result
    }
    fn load(world: &Path, packages: &[PathBuf]) -> Self {
        // Use world release, not the newest renderer pack. An unversioned new
        // world can use the explicitly selected installation; never silently
        // upgrade an old world to that installation's newest block IDs.
        let version = world_version(world)
            .filter(|v| v.len() >= 3)
            .or_else(|| installed_version(packages));
        let mut label = "?".to_owned();
        let mut coverage = "MapViewer.material.coverage_missing".to_owned();
        let mut sources = BTreeMap::<String, Source>::new();
        if let Some(version) = version.as_ref() {
            label = dotted(&version[..version.len().min(4)]);
            if let Some(exact) = persisted_sources(&label) {
                sources = exact;
                coverage = "MapViewer.material.coverage_persisted".into();
            } else {
                let release = dotted(&version[..3]);
                if let Some(palette) = runtime_palette_for(&release) {
                    label = release;
                    for state in palette.states() {
                        if valid_id(state.name()) {
                            let entry = sources
                                .entry(state.name().to_owned())
                                .or_insert_with(|| Source::Runtime(Vec::new()));
                            if let Source::Runtime(states) = entry {
                                states.push(state);
                            }
                        }
                    }
                    for source in sources.values_mut() {
                        if let Source::Runtime(states) = source {
                            states.sort_unstable_by(|a, b| a.states().cmp(b.states()));
                        }
                    }
                    coverage = "MapViewer.material.coverage_runtime".into();
                }
            }
        }
        let vanilla_count = sources.len();
        let behavior=enabled_behavior_packs(world);
        for (id, state) in custom_blocks(&behavior) {
            if !id.starts_with("minecraft:") {
                sources
                    .entry(id)
                    .or_insert_with(|| state.map_or(Source::Unverified, Source::Declared));
            }
        }
        // Read only version-compatible vanilla language resources and enabled
        // custom pack translations. Renderer assets from a different release
        // cannot register a block. No geometry or texture decoding for search.
        let matching = version.as_ref().map_or_else(Vec::new, |version| {
            matching_language_packages(packages, version)
        });
        if let Some(release)=version.as_ref() {
            for package in &matching {
                for id in game_item_ids(package,release) { sources.entry(id).or_insert(Source::Item); }
            }
        }
        for id in custom_item_ids(&behavior) { sources.entry(id).or_insert(Source::Item); }
        let mut pack_roots = resource_pack::vanilla_roots_for_packages(matching.iter());
        for root in enabled_resource_packs(world) {
            resource_pack::append_unique_path(&mut pack_roots, root);
        }
        let labels = block_labels(&pack_roots, &sources);
        let entries = sources
            .into_iter()
            .map(|(id, source)| {
                let name = id.strip_prefix("minecraft:").unwrap_or(&id);
                let (zh, en) = labels.get(&id).cloned().unwrap_or_default();
                let english = en.unwrap_or_else(|| name.replace('_', " "));
                let label = zh.unwrap_or_else(|| english.clone());
                let label_key = label.to_lowercase();
                let searchable = format!("{id} {label_key} {}", english.to_lowercase());
                Entry {
                    id,
                    label,
                    english,
                    searchable,
                    label_key,
                    source,
                }
            })
            .collect();
        Self {
            version: label,
            coverage,
            vanilla_count,
            entries,
        }
    }
    pub fn exact(&self, query: &str) -> Option<usize> {
        let id = normalize_id(query.trim())?;
        self.entries
            .binary_search_by(|entry| entry.id.cmp(&id))
            .ok()
    }
    pub fn matches(&self, query: &str) -> Vec<usize> {
        let query = query.trim().to_lowercase();
        // Only numeric row indices are collected; no registry states, strings
        // or texture assets are cloned on each keystroke.
        let mut ranked: [Vec<usize>; 8] = std::array::from_fn(|_| Vec::new());
        let words = query.split_whitespace().collect::<Vec<_>>();
        let id_prefix = words.join("_");
        for (i, entry) in self.entries.iter().enumerate() {
            let short = entry.id.strip_prefix("minecraft:").unwrap_or(&entry.id);
            let rank = if query == entry.id || query == short {
                0
            } else if query.is_empty()
                || entry.id.starts_with(&query)
                || short.starts_with(&query)
                || short.starts_with(&id_prefix)
                || entry.id.starts_with(&id_prefix)
            {
                1
            } else if entry.label_key.starts_with(&query) {
                2
            } else if words.iter().all(|word| entry.searchable.contains(word)) {
                3
            } else {
                continue;
            };
            ranked[rank * 2 + usize::from(!entry.available())].push(i);
        }
        ranked.into_iter().flatten().collect()
    }
}

/// Read only declared and currently enabled behavior packs, respecting UUID and
/// version. A resource-pack texture/model never registers a custom block.
pub(super) fn enabled_behavior_packs(world: &Path) -> Vec<PathBuf> {
    enabled_packs(world, "behavior", "data")
}
pub(super) fn enabled_resource_packs(world: &Path) -> Vec<PathBuf> {
    enabled_packs(world, "resource", "resources")
}
fn enabled_packs(world: &Path, kind: &str, module: &str) -> Vec<PathBuf> {
    let mut output = Vec::new();
    let Ok(Value::Array(packs)) =
        bedrock_block_model::read_pack_json(&world.join(format!("world_{kind}_packs.json")))
    else {
        return output;
    };
    let roots = resource_pack::roots_for_world(world)
        .into_iter()
        .map(|root| root.with_file_name(format!("{kind}_packs")))
        .collect::<Vec<_>>();
    for pack in packs {
        let Some(uuid) = pack
            .get("pack_id")
            .or_else(|| pack.get("uuid"))
            .and_then(Value::as_str)
            .and_then(|id| uuid::Uuid::parse_str(id.trim_matches(['{', '}'])).ok())
        else {
            continue;
        };
        let Some(expected_version) = pack.get("version") else {
            continue;
        };
        let candidate = roots.iter().find_map(|root| {
            let entries = std::fs::read_dir(root).ok()?;
            entries
                .flatten()
                .filter_map(|entry| {
                    if !entry.file_type().ok()?.is_dir() {
                        return None;
                    }
                    let path = entry.path();
                    let manifest =
                        bedrock_block_model::read_pack_json(&path.join("manifest.json")).ok()?;
                    (manifest["header"]["uuid"]
                        .as_str()
                        .and_then(|id| uuid::Uuid::parse_str(id).ok())
                        == Some(uuid)
                        && manifest["header"]["version"] == *expected_version
                        && manifest["modules"]
                            .as_array()
                            .is_some_and(|modules| modules.iter().any(|m| m["type"] == module)))
                    .then_some(path)
                })
                .next()
        });
        if let Some(path) = candidate {
            resource_pack::append_unique_path(&mut output, path);
        }
    }
    output
}
/// Prefer the highest compatible native crafting catalog shipped by the
/// selected installation. This is directory evidence, not a runnable item registry.
fn game_item_ids(package:&Path,release:&[u32])->Vec<String>{
    let Some(base)=["data/behavior_packs","behavior_packs"].into_iter().map(|root|package.join(root)).find(|p|p.is_dir()) else{return vec![];};
    let mut candidates=Vec::new();
    if let Ok(entries)=std::fs::read_dir(base){
        for e in entries.flatten(){
            let name=e.file_name();
            let Some(name)=name.to_str() else{continue};
            let version=if name=="vanilla"{vec![0,0,0]}else if let Some(name)=name.strip_prefix("vanilla_"){
                let Ok(mut version)=name.split('.').map(str::parse::<u32>).collect::<Result<Vec<_>,_>>() else{continue};
                version.resize(3,0);version
            }else{continue};
            if version.as_slice()> &release[..3]{continue;}
            let path=e.path().join("item_catalog/crafting_item_catalog.json");
            if path.is_file(){candidates.push((version,path));}
        }
    }
    candidates.sort_unstable_by(|a,b|b.0.cmp(&a.0));
    for (_,path) in candidates {
        let Ok(value)=bedrock_block_model::read_pack_json(&path) else{continue};
        let Some(categories)=value["minecraft:crafting_items_catalog"]["categories"].as_array() else{continue};
        let ids=categories.iter().filter_map(|c|c["groups"].as_array()).flatten()
            .filter_map(|g|g["items"].as_array()).flatten()
            .filter_map(|item|item.as_str().or_else(||item["item"].as_str()))
            .filter_map(normalize_id).collect::<Vec<_>>();
        if !ids.is_empty(){return ids;}
    }
    vec![]
}
fn custom_item_ids(paths:&[PathBuf])->Vec<String>{
    paths.iter().flat_map(|root|walkdir::WalkDir::new(root.join("items")).max_depth(16).follow_links(false))
        .filter_map(Result::ok).filter(|entry|entry.file_type().is_file()
            && entry.path().extension().is_some_and(|ext|ext.eq_ignore_ascii_case("json"))
            && entry.metadata().is_ok_and(|meta|meta.len()<=1024*1024))
        .filter_map(|entry|bedrock_block_model::read_pack_json(entry.path()).ok())
        .filter_map(|value| value["minecraft:item"]["description"]["identifier"].as_str().filter(|id| valid_id(id)&&!id.starts_with("minecraft:")).map(str::to_owned))
        .collect()
}

fn custom_blocks(paths: &[PathBuf]) -> BTreeMap<String, Option<BlockState>> {
    let mut output = BTreeMap::new();
    for path in paths {
        for entry in walkdir::WalkDir::new(path.join("blocks"))
            .max_depth(16)
            .follow_links(false)
            .into_iter()
            .filter_map(Result::ok)
        {
            if !entry.file_type().is_file()
                || !entry
                    .path()
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
                || entry.metadata().map_or(true, |m| m.len() > 1024 * 1024)
            {
                continue;
            }
            let Ok(value) = bedrock_block_model::read_pack_json(entry.path()) else {
                continue;
            };
            let description = &value["minecraft:block"]["description"];
            let Some(id) = description["identifier"]
                .as_str()
                .filter(|id| valid_id(id) && !id.starts_with("minecraft:"))
            else {
                continue;
            };
            let state = declared_state(id, description);
            output
                .entry(id.into())
                .and_modify(|existing| {
                    if existing != &state {
                        *existing = None;
                    }
                })
                .or_insert(state);
        }
    }
    output
}
fn declared_state(id: &str, description: &Value) -> Option<BlockState> {
    // Traits may inject built-in placement states. Do not invent their values
    // or write against deprecated experimental property definitions.
    if description.get("traits").is_some() || description.get("properties").is_some() {
        return None;
    }
    let mut states = BTreeMap::new();
    if let Some(properties) = description.get("states") {
        for (key, domain) in properties.as_object()? {
            let first = domain
                .as_array()
                .and_then(|values| values.first())
                .or_else(|| domain.get("values")?.get("min"))?;
            let tag = if let Some(value) = first.as_bool() {
                NbtTag::Byte(i8::from(value))
            } else if let Some(value) = first.as_i64() {
                NbtTag::Int(i32::try_from(value).ok()?)
            } else {
                NbtTag::String(first.as_str()?.into())
            };
            if !valid_id(key) {
                return None;
            }
            states.insert(key.clone(), tag);
        }
    }
    Some(BlockState {
        name: id.into(),
        states,
        version: None,
    })
}
/// Convert old language keys to modern split IDs, but only when the exact
/// candidate is present in the selected registry. No translation creates an ID.
fn label_ids(name: &str, registered: &BTreeMap<String, Source>) -> Vec<String> {
    if name.contains(':') {
        return normalize_id(name)
            .filter(|id| registered.contains_key(id))
            .into_iter()
            .collect();
    }
    if let Some(id) = normalize_id(name).filter(|id| registered.contains_key(id)) {
        return vec![id];
    }
    let Some((base, variant)) = name.rsplit_once('.') else {
        return Vec::new();
    };
    let mut normalized = String::new();
    for ch in variant.chars() {
        if ch.is_ascii_uppercase() && !normalized.is_empty() {
            normalized.push('_');
        }
        normalized.push(ch.to_ascii_lowercase());
    }
    let variant = normalized.as_str();
    let variant = if variant == "silver"
        && matches!(
            base,
            "wool"
                | "carpet"
                | "stained_glass"
                | "stained_glass_pane"
                | "concrete"
                | "concrete_powder"
                | "shulker_box"
                | "stained_hardened_clay"
        ) {
        "light_gray"
    } else {
        variant
    };
    let mut names = vec![format!("{variant}_{base}"), format!("{base}_{variant}")];
    if variant == "default" || variant == base {
        names.push(base.to_owned());
    }
    if base == "stone" && matches!(variant, "granite" | "diorite" | "andesite") {
        names.push(variant.into());
    }
    if base == "stone"
        && let Some(stone) = variant.strip_suffix("_smooth")
    {
        names.push(format!("polished_{stone}"));
    }
    if base == "stained_hardened_clay" {
        names.push(format!("{variant}_terracotta"));
    }
    names
        .into_iter()
        .filter_map(|name| normalize_id(&name))
        .filter(|id| registered.contains_key(id))
        .collect()
}
fn block_labels(
    roots: &[PathBuf],
    registered: &BTreeMap<String, Source>,
) -> BTreeMap<String, (Option<String>, Option<String>)> {
    let mut labels = BTreeMap::<String, (Option<String>, Option<String>)>::new();
    for (locale, chinese) in [("en_US", false), ("zh_CN", true)] {
        for root in roots {
            let path = root.join("texts").join(format!("{locale}.lang"));
            let Ok(text) = std::fs::read_to_string(path) else {
                continue;
            };
            for line in text.lines() {
                let Some((key, value)) = line.trim_start_matches('\u{feff}').split_once('=') else {
                    continue;
                };
                let item_key=key.starts_with("item.");
                let Some(name) = key
                    .strip_prefix(if item_key{"item."}else{"tile."})
                    .and_then(|key| key.strip_suffix(".name"))
                else {
                    continue;
                };
                let value = value.split('\t').next().unwrap_or(value).trim();
                if value.is_empty() {
                    continue;
                }
                for id in label_ids(name, registered) {
                    if item_key && !matches!(registered.get(&id),Some(Source::Item)){continue;}
                    let entry = labels.entry(id).or_default();
                    if chinese {
                        entry.0 = Some(value.to_owned());
                    } else {
                        entry.1 = Some(value.to_owned());
                    }
                }
            }
        }
    }
    labels
}

struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(len)?;
        self.0 = b;
        Some(a)
    }
    fn byte(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn var(&mut self) -> Option<usize> {
        let mut value = 0usize;
        for shift in (0..usize::BITS).step_by(7) {
            let byte = self.byte()?;
            value = value.checked_add(usize::from(byte & 127).checked_shl(shift)?)?;
            if byte & 128 == 0 {
                return Some(value);
            }
        }
        None
    }
    fn text(&mut self) -> Option<&'a str> {
        let len = self.var()?;
        std::str::from_utf8(self.take(len)?).ok()
    }
    fn tag(&mut self) -> Option<NbtTag> {
        Some(match self.byte()? {
            1 => NbtTag::Byte(self.byte()? as i8),
            2 => NbtTag::Short(i16::from_le_bytes(self.take(2)?.try_into().ok()?)),
            3 => NbtTag::Int(i32::from_le_bytes(self.take(4)?.try_into().ok()?)),
            4 => NbtTag::Long(i64::from_le_bytes(self.take(8)?.try_into().ok()?)),
            5 => NbtTag::Float(f32::from_le_bytes(self.take(4)?.try_into().ok()?)),
            6 => NbtTag::Double(f64::from_le_bytes(self.take(8)?.try_into().ok()?)),
            8 => NbtTag::String(self.text()?.into()),
            _ => return None,
        })
    }
}
fn decode_states(bytes: &[u8], id: &str, version: i32) -> Option<Vec<BlockState>> {
    let mut r = Reader(bytes);
    if r.take(8)? != b"BMCBLB01" {
        return None;
    }
    let count = r.var()?;
    let mut fields = Vec::with_capacity(count);
    for _ in 0..count {
        let name = r.text()?;
        let count = r.var()?;
        let values = (0..count).map(|_| r.tag()).collect::<Option<Vec<_>>>()?;
        fields.push((name, values));
    }
    let count = r.var()?;
    let mut states = Vec::with_capacity(count);
    for _ in 0..count {
        let mut properties = BTreeMap::new();
        for (name, values) in &fields {
            let position = r.var()?;
            if position != 0 {
                properties.insert((*name).into(), values.get(position - 1)?.clone());
            }
        }
        states.push(BlockState {
            name: id.into(),
            states: properties,
            version: Some(version),
        });
    }
    r.0.is_empty().then_some(states)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[::std::prelude::v1::test]
    fn captured_default_and_all_states_decode() {
        for (version, count, total) in [
            ("1.26.66.1", 1480, 23953),
            ("1.26.70.3", 1507, 25040),
            ("1.26.71.1", 1507, 25040),
        ] {
            let sources = persisted_sources(version).unwrap();
            assert_eq!(sources.len(), count);
            let states = sources
                .into_iter()
                .map(|(id, source)| {
                    Entry {
                        id,
                        label: String::new(),
                        english: String::new(),
                        source,
                        searchable: String::new(),
                        label_key: String::new(),
                    }
                    .variants()
                    .len()
                })
                .sum::<usize>();
            assert_eq!(states, total);
        }
    }
    #[::std::prelude::v1::test]
    fn runtime_index_uses_world_release_and_search_does_not_admit_unknown() {
        use bedrock_world::world::{CreateOptions, FlatWorldPlan};
        let temp = tempfile::tempdir().unwrap();
        let world = temp.path().join("world");
        let mut options = CreateOptions::new("catalog oracle", 1);
        options.last_opened_with_version = Some([1, 26, 40, 5, 0]);
        FlatWorldPlan::parse(1, 1, "stone*1")
            .unwrap()
            .create_new(&world, options)
            .unwrap();
        let pack = temp.path().join("26.40");
        std::fs::create_dir_all(pack.join("data/resource_packs/vanilla/texts")).unwrap();
        std::fs::write(
            pack.join("appxmanifest.xml"),
            r#"<Package><Identity Name="Minecraft" Version="1.26.4005.0" /></Package>"#,
        )
        .unwrap();
        std::fs::write(pack.join("data/resource_packs/vanilla/texts/zh_CN.lang"),"tile.oak_stairs.name=橡木楼梯\ntile.stained_glass.white.name=白色玻璃\ntile.stone.stone.name=石头\nitem.diamond_sword.name=钻石剑\n").unwrap();
        let item_dir=pack.join("data/behavior_packs/vanilla_1.26.40/item_catalog");
        std::fs::create_dir_all(&item_dir).unwrap();
        std::fs::write(item_dir.join("crafting_item_catalog.json"),serde_json::json!({"minecraft:crafting_items_catalog":{"categories":[{"groups":[{"items":["minecraft:diamond_sword","minecraft:stone"]}]}]}}).to_string()).unwrap();
        let catalog = BlockCatalog::shared(&world, &[pack.clone()]);
        assert!(Arc::ptr_eq(
            &catalog,
            &BlockCatalog::shared(&world, &[pack])
        ));
        assert_eq!(
            catalog.entries[catalog.matches("橡木楼梯")[0]].id,
            "minecraft:oak_stairs"
        );
        assert_eq!(
            catalog.entries[catalog.matches("白色玻璃")[0]].id,
            "minecraft:white_stained_glass"
        );

        assert_eq!(catalog.version, "1.26.40");
        eprintln!(
            "runtime vanilla IDs={} entries={}",
            catalog.vanilla_count,
            catalog.entries.len()
        );
        assert!(catalog.vanilla_count > 1200);
        let stone = catalog.exact("stone").unwrap();
        assert_eq!(catalog.entries[stone].id, "minecraft:stone");
        let matches = catalog.matches("oak stair");
        assert_eq!(catalog.entries[matches[0]].id, "minecraft:oak_stairs");
        let stair = &catalog.entries[catalog.exact("oak_stairs").unwrap()];
        let variants = stair.variants();
        assert!(variants.len() > 1);
        assert!(
            variants
                .iter()
                .all(|state| state.version.is_some() && !state.states.is_empty())
        );
        assert!(catalog.exact("definitely:unregistered").is_none());
        assert!(catalog.exact("unknown:texture_only").is_none());
        let item=&catalog.entries[catalog.matches("钻石剑")[0]];
        assert_eq!(item.id,"minecraft:diamond_sword");
        assert!(item.is_item() && !item.available() && item.variants().is_empty());
    }

    #[::std::prelude::v1::test]
    fn custom_index_requires_enabled_matching_pack_and_permits_valid_defaults() {
        let world = tempfile::tempdir().unwrap();
        let pack = world.path().join("behavior_packs/test");
        std::fs::create_dir_all(pack.join("blocks")).unwrap();
        let uuid = "12345678-1234-1234-1234-123456789abc";
        std::fs::write(pack.join("manifest.json"),serde_json::json!({"header":{"uuid":uuid,"version":[1,0,0]},"modules":[{"type":"data"}]}).to_string()).unwrap();
        std::fs::write(pack.join("blocks/lamp.json"),serde_json::json!({"minecraft:block":{"description":{"identifier":"example:lamp","states":{"example:lit":[false,true]}}}}).to_string()).unwrap();
        let refs = world.path().join("world_behavior_packs.json");
        std::fs::write(
            &refs,
            serde_json::json!([{"pack_id":uuid,"version":[2,0,0]}]).to_string(),
        )
        .unwrap();
        assert!(custom_blocks(&enabled_behavior_packs(world.path())).is_empty());
        std::fs::write(
            &refs,
            serde_json::json!([{"pack_id":uuid,"version":[1,0,0]}]).to_string(),
        )
        .unwrap();
        let result = custom_blocks(&enabled_behavior_packs(world.path()));
        let state = result["example:lamp"].as_ref().unwrap();
        assert_eq!(state.states["example:lit"], NbtTag::Byte(0));
        assert!(state.version.is_none());
        let resources=world.path().join("resource_packs/test");
        std::fs::create_dir_all(resources.join("texts")).unwrap();
        let id="12345678-1234-1234-1234-123456789abd";
        std::fs::write(resources.join("manifest.json"),serde_json::json!({"header":{"uuid":id,"version":[1,0,0]},"modules":[{"type":"resources"}]}).to_string()).unwrap();
        std::fs::write(resources.join("texts/zh_CN.lang"),"tile.example:lamp.name=自定义灯\ntile.unregistered:lamp.name=假方块\n").unwrap();
        std::fs::write(world.path().join("world_resource_packs.json"),serde_json::json!([{"pack_id":id,"version":[1,0,0]}]).to_string()).unwrap();
        let catalog=BlockCatalog::shared(world.path(),&[]);
        assert_eq!(catalog.entries[catalog.matches("自定义灯")[0]].id,"example:lamp");
        assert!(catalog.matches("假方块").is_empty());
    }

    #[::std::prelude::v1::test]
    fn declared_defaults_are_typed_not_guessed() {
        let value = serde_json::json!({"states":{"example:lit":[false,true],"example:shape":["round","square"],"example:count":{"values":{"min":2,"max":4}}}});
        let state = declared_state("example:lamp", &value).unwrap();
        assert_eq!(state.states["example:lit"], NbtTag::Byte(0));
        assert_eq!(
            state.states["example:shape"],
            NbtTag::String("round".into())
        );
        assert_eq!(state.states["example:count"], NbtTag::Int(2));
        assert!(declared_state("example:door", &serde_json::json!({"traits":{}})).is_none());
        assert!(!valid_id("example:no:more"));
    }
}
