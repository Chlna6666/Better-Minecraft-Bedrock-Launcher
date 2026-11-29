use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter};
use std::path::{Component, Path, PathBuf};

use zip::ZipArchive;

use super::lip::{AssetPlacement, PlacementKind};

pub(super) struct ZipPlan {
    entries: Vec<(usize, PathBuf)>,
}

pub(super) fn plan_zip(
    archive_path: &Path,
    placements: &[AssetPlacement],
    strip_archive_root: bool,
    format4: bool,
) -> Result<ZipPlan, String> {
    let mut archive = open_zip(archive_path)?;
    let mut planned = vec![Vec::new(); placements.len()];
    for index in 0..archive.len() {
        let entry = archive.by_index(index)
            .map_err(|error| format!("读取 Lip ZIP 条目失败: {error}"))?;
        if entry.is_dir() {
            continue;
        }
        if entry.unix_mode().is_some_and(|mode| mode & 0o170000 == 0o120000) {
            return Err("Lip ZIP 不允许符号链接".to_string());
        }
        let enclosed = entry.enclosed_name().ok_or_else(|| {
            format!("Lip ZIP 包含不安全路径: {}", String::from_utf8_lossy(entry.name_raw()))
        })?;
        let package_path = normalized_archive_path(&enclosed, strip_archive_root)?;
        if format4 && strip_archive_root && matches!(package_path.as_str(), "lip.toml" | "tooth.json") {
            continue;
        }
        for (placement, destinations) in placements.iter().zip(&mut planned) {
            for destination in placement_destinations(&package_path, std::slice::from_ref(placement))? {
                validate_relative_path(&destination.to_string_lossy())?;
                destinations.push((index, destination));
            }
        }
    }
    if format4 && placements.iter().zip(&planned).any(|(placement, entries)| {
        entries.is_empty() && placement.kind != PlacementKind::Glob
    }) {
        return Err("Lip 资产缺少 place 指定的源文件或目录".to_string());
    }
    // Last placement wins. Resolve it before decompression so overlapping
    // placements never write the same destination repeatedly.
    let mut destinations = BTreeMap::new();
    for (index, path) in planned.into_iter().flatten() {
        let key = path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
        if let Some((_, previous)) = destinations.insert(key, (index, path.clone()))
            && previous != path
        {
            return Err(format!("Lip ZIP 资产存在大小写路径冲突: {}", path.display()));
        }
    }
    let mut entries = destinations.into_values().collect::<Vec<_>>();
    entries.sort_unstable_by_key(|(index, _)| *index);
    Ok(ZipPlan { entries })
}

fn open_zip(path: &Path) -> Result<ZipArchive<BufReader<File>>, String> {
    let file = File::open(path)
        .map_err(|error| format!("打开 Lip 资产失败 {}: {error}", path.display()))?;
    ZipArchive::new(BufReader::new(file))
        .map_err(|error| format!("解析 Lip ZIP 失败 {}: {error}", path.display()))
}

impl ZipPlan {
    pub(super) fn validate_destinations(&self, game_directory: &Path) -> Result<(), String> {
        for (_, relative) in &self.entries {
            safe_destination(game_directory, relative)?;
        }
        Ok(())
    }
}

pub(super) fn install_zip_asset(
    archive_path: &Path,
    game_directory: &Path,
    plan: ZipPlan,
    preserve: &[String],
) -> Result<Vec<PathBuf>, String> {
    let mut archive = open_zip(archive_path)?;
    let mut installed_files = Vec::with_capacity(plan.entries.len());
    for (index, relative) in plan.entries {
        let destination = safe_destination(game_directory, &relative)?;
        if destination.exists() && is_preserved(&relative, preserve) {
            installed_files.push(destination);
            continue;
        }
        let mut entry = archive.by_index(index)
            .map_err(|error| format!("读取 Lip ZIP 条目失败: {error}"))?;
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                format!("创建 Lip 安装目录失败 {}: {error}", parent.display())
            })?;
        }
        let target = File::create(&destination).map_err(|error| {
            format!("创建 Lip 安装文件失败 {}: {error}", destination.display())
        })?;
        let mut writer = BufWriter::new(target);
        io::copy(&mut entry, &mut writer).map_err(|error| {
            format!("写入 Lip 安装文件失败 {}: {error}", destination.display())
        })?;
        std::io::Write::flush(&mut writer).map_err(|error| error.to_string())?;
        installed_files.push(destination);
    }
    installed_files.sort();
    installed_files.dedup();
    Ok(installed_files)
}

pub(super) fn install_uncompressed_asset(
    source: &Path,
    game_directory: &Path,
    placements: &[AssetPlacement],
) -> Result<Vec<PathBuf>, String> {
    let destinations = placement_destinations("", placements)?;
    let mut installed_files = Vec::with_capacity(destinations.len());
    for destination in destinations {
        let destination = safe_destination(game_directory, &destination)?;
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| format!("创建 Lip 安装目录失败: {error}"))?;
        }
        fs::copy(source, &destination).map_err(|error| {
            format!(
                "复制 Lip 资产失败 {} -> {}: {error}",
                source.display(),
                destination.display()
            )
        })?;
        installed_files.push(destination);
    }
    Ok(installed_files)
}

fn normalized_archive_path(path: &Path, strip_archive_root: bool) -> Result<String, String> {
    let components = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(value) => value.to_str().map(ToOwned::to_owned),
            _ => None,
        })
        .collect::<Vec<_>>();
    let start = usize::from(strip_archive_root);
    if components.len() <= start {
        return Err(format!("Lip ZIP 条目路径无效: {}", path.display()));
    }
    Ok(components[start..].join("/"))
}

fn placement_destinations(
    package_path: &str,
    placements: &[AssetPlacement],
) -> Result<Vec<PathBuf>, String> {
    let package_path = package_path.replace('\\', "/");
    let mut destinations = Vec::new();
    for placement in placements {
        if !placement.destination.is_empty() {
            validate_relative_path(&placement.destination)?;
        }
        match placement.kind {
            PlacementKind::Dir => {
                let source = placement.src.trim_start_matches('/').replace('\\', "/");
                let source = source.trim_end_matches('/');
                let relative = if source.is_empty() {
                    Some(package_path.as_str())
                } else {
                    package_path
                        .strip_prefix(source)
                        .and_then(|value| value.strip_prefix('/'))
                };
                if let Some(relative) = relative.filter(|value| !value.is_empty()) {
                    destinations.push(Path::new(&placement.destination).join(relative));
                }
            }
            PlacementKind::File if file_pattern_matches(&placement.src, &package_path) => {
                let destination = Path::new(&placement.destination);
                let final_path = if placement.src.contains('*') || placement.src.contains('?') {
                    let file_name = Path::new(&package_path)
                        .file_name()
                        .ok_or_else(|| format!("Lip placement 源路径无文件名: {package_path}"))?;
                    destination.join(file_name)
                } else {
                    destination.to_path_buf()
                };
                destinations.push(final_path);
            }
            PlacementKind::File => {}
            PlacementKind::Glob if glob_matches(&placement.src, &package_path) => {
                let prefix_len = placement.src.split('/').take_while(|segment| !segment.contains(['*', '?', '['])).count();
                let relative = package_path.split('/').skip(prefix_len).collect::<Vec<_>>().join("/");
                if !relative.is_empty() {
                    destinations.push(Path::new(&placement.destination).join(relative));
                }
            }
            PlacementKind::Glob => {}
        }
    }
    Ok(destinations)
}

fn file_pattern_matches(pattern: &str, package_path: &str) -> bool {
    let pattern = pattern.replace('\\', "/");
    if !pattern.contains(['*', '?']) {
        return pattern == package_path;
    }
    wildcard_matches(pattern.as_bytes(), package_path.as_bytes())
}

fn wildcard_matches(pattern: &[u8], value: &[u8]) -> bool {
    let (mut pattern_index, mut value_index) = (0, 0);
    let (mut star_index, mut star_value_index) = (None, 0);
    while value_index < value.len() {
        if pattern.get(pattern_index) == Some(&b'*') {
            star_index = Some(pattern_index);
            pattern_index += 1;
            star_value_index = value_index;
            continue;
        }
        let matched = match pattern.get(pattern_index) {
            Some(b'?') => Some(pattern_index + 1),
            Some(b'[') => match_class(pattern, pattern_index, value[value_index]),
            Some(byte) if *byte == value[value_index] => Some(pattern_index + 1),
            _ => None,
        };
        if let Some(next) = matched {
            pattern_index = next;
            value_index += 1;
        } else if let Some(star) = star_index {
            pattern_index = star + 1;
            star_value_index += 1;
            value_index = star_value_index;
        } else {
            return false;
        }
    }
    pattern[pattern_index..].iter().all(|byte| *byte == b'*')
}

fn match_class(pattern: &[u8], start: usize, value: u8) -> Option<usize> {
    let mut index = start + 1;
    let negated = matches!(pattern.get(index), Some(b'!' | b'^'));
    index += usize::from(negated);
    let mut matched = false;
    let mut has_member = false;
    while let Some(&byte) = pattern.get(index) {
        if byte == b']' && has_member {
            return (matched != negated).then_some(index + 1);
        }
        has_member = true;
        if pattern.get(index + 1) == Some(&b'-')
            && let Some(&last) = pattern.get(index + 2)
            && last != b']'
        {
            matched |= byte <= value && value <= last;
            index += 3;
        } else {
            matched |= byte == value;
            index += 1;
        }
    }
    None
}

/// Reject malformed bracket expressions before staging, including POSIX
/// named classes. Matching is independent of the process locale.
pub(super) fn validate_glob(pattern: &str) -> Result<(), String> {
    if pattern.is_empty() || pattern.starts_with('/') || pattern.contains("//") || pattern.contains('\\') {
        return Err(format!("无效 Lip glob: {pattern}"));
    }
    for segment in pattern.split('/') {
        let mut index = 0;
        while let Some(character) = segment[index..].chars().next() {
            if character == '[' {
                let Some((next, _)) = posix_class(segment, index, '\0', false) else {
                    return Err(format!("无效 Lip glob 字符组: {pattern}"));
                };
                index = next;
            } else {
                index += character.len_utf8();
            }
        }
    }
    Ok(())
}

fn fold(character: char, ignore_case: bool) -> char {
    if ignore_case { character.to_ascii_lowercase() } else { character }
}

fn named_class(name: &str, value: char, ignore_case: bool) -> Option<bool> {
    Some(match name {
        "alnum" => value.is_ascii_alphanumeric(),
        "alpha" => value.is_ascii_alphabetic(),
        "blank" => matches!(value, ' ' | '\t'),
        "cntrl" => value.is_ascii_control(),
        "digit" => value.is_ascii_digit(),
        "graph" => value.is_ascii_graphic(),
        "lower" => value.is_ascii_lowercase() || (ignore_case && value.is_ascii_uppercase()),
        "print" => value.is_ascii_graphic() || value == ' ',
        "punct" => value.is_ascii_punctuation(),
        "space" => matches!(value, ' ' | '\t' | '\n' | '\r' | '\u{000b}' | '\u{000c}'),
        "upper" => value.is_ascii_uppercase() || (ignore_case && value.is_ascii_lowercase()),
        "xdigit" => value.is_ascii_hexdigit(),
        _ => return None,
    })
}

fn posix_class(pattern: &str, start: usize, value: char, ignore_case: bool) -> Option<(usize, bool)> {
    let mut index = start + 1;
    let negated = matches!(pattern.as_bytes().get(index), Some(b'!' | b'^'));
    index += usize::from(negated);
    let mut any = false;
    let mut matched = false;
    while let Some(character) = pattern[index..].chars().next() {
        if character == ']' && any {
            return Some((index + 1, matched != negated));
        }
        any = true;
        let suffix = &pattern[index..];
        if let Some(named) = suffix.strip_prefix("[:") {
            let end = named.find(":]")?;
            matched |= named_class(&named[..end], value, ignore_case)?;
            index += end + 4;
            continue;
        }
        // Single-character collating/equivalence elements are supported in
        // the locale-independent matcher; multi-character locale rules aren't.
        if let Some(symbol) = suffix.strip_prefix("[.").or_else(|| suffix.strip_prefix("[=")) {
            let delimiter = if suffix.starts_with("[.") { ".]" } else { "=]" };
            let end = symbol.find(delimiter)?;
            let mut characters = symbol[..end].chars();
            let member = characters.next()?;
            if characters.next().is_some() {
                return None;
            }
            matched |= fold(member, ignore_case) == fold(value, ignore_case);
            index += end + 4;
            continue;
        }
        index += character.len_utf8();
        if let Some(range) = pattern[index..].strip_prefix('-')
            && let Some(last) = range.chars().next()
            && last != ']'
        {
            let first = fold(character, ignore_case);
            let last_folded = fold(last, ignore_case);
            if first > last_folded {
                return None;
            }
            let value = fold(value, ignore_case);
            matched |= first <= value && value <= last_folded;
            index += 1 + last.len_utf8();
        } else {
            matched |= fold(character, ignore_case) == fold(value, ignore_case);
        }
    }
    None
}

fn segment_matches(pattern: &str, value: &str, ignore_case: bool) -> bool {
    let (mut p, mut v) = (0, 0);
    let mut star = None;
    while let Some(character) = value[v..].chars().next() {
        if pattern.as_bytes().get(p) == Some(&b'*') {
            p += 1;
            star = Some((p, v));
            continue;
        }
        let next = match pattern[p..].chars().next() {
            Some('?') => Some(p + 1),
            Some('[') => posix_class(pattern, p, character, ignore_case)
                .and_then(|(next, matched)| matched.then_some(next)),
            Some(literal) if fold(literal, ignore_case) == fold(character, ignore_case) => {
                Some(p + literal.len_utf8())
            }
            _ => None,
        };
        if let Some(next) = next {
            p = next;
            v += character.len_utf8();
        } else if let Some((after_star, consumed)) = star {
            let Some(next) = value[consumed..].chars().next() else {
                return false;
            };
            v = consumed + next.len_utf8();
            star = Some((after_star, v));
            p = after_star;
        } else {
            return false;
        }
    }
    pattern[p..].bytes().all(|byte| byte == b'*')
}

pub(super) fn plan_mcmod(archive_path: &Path) -> Result<ZipPlan, String> {
    let mut archive = open_zip(archive_path)?;
    let entry = archive.by_name("manifest.json").map_err(|error| format!("mcmod 缺少 manifest.json: {error}"))?;
    if entry.size() > 1024 * 1024 {
        return Err("mcmod manifest.json 过大".to_string());
    }
    let manifest: serde_json::Value = serde_json::from_reader(entry).map_err(|error| error.to_string())?;
    let name = manifest.get("name").and_then(serde_json::Value::as_str)
        .filter(|name| {
            name.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                && !name.ends_with('.')
        }).ok_or_else(|| "无效 mcmod 名称".to_string())?;
    drop(archive);
    let placement = AssetPlacement {
        kind: PlacementKind::Dir,
        src: String::new(),
        destination: format!("mods/{name}/"),
    };
    plan_zip(archive_path, &[placement], false, true)
}

pub(super) fn is_preserved(path: &Path, patterns: &[String]) -> bool {
    let path = path.to_string_lossy().replace('\\', "/");
    patterns.iter().any(|pattern| glob_matches_case(pattern, &path, true))
}

fn glob_matches(pattern: &str, path: &str) -> bool {
    glob_matches_case(pattern, path, false)
}

fn glob_matches_case(pattern: &str, path: &str, ignore_case: bool) -> bool {
    let directory = pattern.ends_with('/');
    let pattern = pattern.trim_end_matches('/').split('/').collect::<Vec<_>>();
    let path = path.split('/').collect::<Vec<_>>();
    // Dynamic programming keeps recursive ** matching bounded by segment counts.
    let mut row = vec![false; path.len() + 1];
    row[0] = true;
    for segment in pattern {
        let mut next = vec![false; path.len() + 1];
        if segment == "**" {
            next[0] = row[0];
            for index in 1..=path.len() {
                next[index] = row[index] || next[index - 1];
            }
        } else {
            for (index, value) in path.iter().enumerate() {
                next[index + 1] = row[index] && segment_matches(segment, value, ignore_case);
            }
        }
        row = next;
    }
    if directory {
        row.iter().take(path.len()).any(|matched| *matched)
    } else {
        row[path.len()]
    }
}

pub(super) fn safe_destination(game_directory: &Path, relative: &Path) -> Result<PathBuf, String> {
    validate_relative_path(&relative.to_string_lossy())?;
    let mut destination = game_directory.to_path_buf();
    for component in relative.components() {
        destination.push(component);
        match fs::symlink_metadata(&destination) {
            Ok(metadata) if is_link(&metadata) => {
                return Err(format!("Lip 安装路径包含链接或重解析点: {}", destination.display()));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(format!("读取 Lip 路径失败 {}: {error}", destination.display())),
        }
    }
    Ok(destination)
}

pub(super) fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    metadata.file_type().is_symlink()
}

fn validate_relative_path(path: &str) -> Result<(), String> {
    let normalized = path.replace('\\', "/");
    if normalized.starts_with('/') || normalized.split('/').any(|segment| {
        let stem = segment.split('.').next().unwrap_or_default().to_ascii_uppercase();
        segment.contains(':') || segment.ends_with(' ') || segment.ends_with('.')
            || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && matches!(stem.as_bytes()[3], b'1'..=b'9'))
    }) || normalized.split('/').next().is_some_and(|segment| {
        segment.eq_ignore_ascii_case(".lip")
            || segment.eq_ignore_ascii_case(".bmcbl-levilamina-lock.json")
            || segment.eq_ignore_ascii_case(".bmcbl-levilamina-lock.json.tmp")
            || segment.to_ascii_lowercase().starts_with(".bmcbl-lip-txn-")
    }) {
        return Err(format!("Lip placement 目标路径不安全: {path}"));
    }
    let path = Path::new(path);
    if path.as_os_str().is_empty()
        || path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(format!("Lip placement 目标路径不安全: {}", path.display()));
    }
    Ok(())
}

#[cfg(test)]
#[path = "archive_tests.rs"]
mod tests;
