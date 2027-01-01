use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const LOCALE_CODES: [&str; 5] = ["zh-CN", "zh-TW", "en-US", "ja-JP", "ko-KR"];
const MAGIC: &[u8; 8] = b"BMCLANG2";
const HEADER_LEN: usize = 32;
const KEY_RECORD_LEN: usize = 3;
const VALUE_RECORD_LEN: usize = 7;
const PART_RECORD_LEN: usize = 6;
/// Largest representable 24-bit offset. Real offsets must stay below it because
/// value records reuse it as the "translation absent" marker.
const OFFSET_SENTINEL: u32 = 0x00FF_FFFF;

/// Read the five embedded language files and write the compact binary catalog.
///
/// Small feature-specific translations may live in `assets/locales/extra/<locale>.lang`. Extra
/// entries are appended after the primary catalog, so the normal last-key-wins parser can both add
/// new keys and intentionally override an existing translation without rewriting the large base
/// language files.
pub fn generate(
    manifest_dir: &Path,
    out_dir: &Path,
    target_os: &str,
    target_arch: &str,
) -> io::Result<()> {
    let paths = locale_paths(manifest_dir);
    let extra_paths = locale_extra_paths(manifest_dir);
    for path in paths.iter().chain(extra_paths.iter()) {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    let sources = paths
        .iter()
        .zip(extra_paths.iter())
        .map(|(path, extra_path)| {
            let mut source = fs::read_to_string(path)?;
            match fs::read_to_string(extra_path) {
                Ok(extra) => {
                    if !source.ends_with('\n') {
                        source.push('\n');
                    }
                    source.push_str(&extra);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            Ok(source)
        })
        .collect::<io::Result<Vec<_>>>()?;
    let source_refs = sources.iter().map(String::as_str).collect::<Vec<_>>();
    let Pack { bytes, excluded } = pack(&source_refs, target_os, target_arch)?;
    write_if_changed(&out_dir.join("locales.bin"), &bytes)?;
    // This function is called only in a const block: omitted keys are checked
    // during compilation, not stored as a second dictionary in the launcher.
    let mut guard = String::from(
        "const fn assert_target_key(key: &str) {\nmatch key.as_bytes() {\n[b'@', ..] => panic!(\"use logical translation keys without the source platform qualifier\"),\n",
    );
    for key in excluded {
        guard.push_str(&format!(
            "b{key:?} => panic!(\"translation is unavailable on this target: {key}\"),\n"
        ));
    }
    guard.push_str("_ => (),\n} }\n");
    write_if_changed(&out_dir.join("locale_target.rs"), guard.as_bytes())
}

type Entries<'a> = BTreeMap<&'a str, &'a str>;

struct Pack<'a> {
    bytes: Vec<u8>,
    excluded: BTreeSet<&'a str>,
}

/// A source qualifier describes the target, never the user's language, build
/// host, or the platforms a translated sentence happens to mention.
fn split_scope(key: &str) -> io::Result<(Option<&str>, &str)> {
    let Some(qualified) = key.strip_prefix('@') else {
        return Ok((None, key));
    };
    let (os, logical) = qualified
        .split_once('.')
        .ok_or_else(|| io_error(format!("invalid scoped key: {key}")))?;
    if !matches!(os, "windows" | "linux" | "macos" | "windows-arm64")
        || logical.is_empty()
        || !logical
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(io_error(format!("invalid platform or logical key: {key}")));
    }
    Ok((Some(os), logical))
}

fn parameters(mut text: &str) -> Vec<&str> {
    let mut names = Vec::new();
    while let Some((_, tail)) = text.split_once("{{") {
        let Some((name, rest)) = tail.split_once("}}") else {
            break;
        };
        names.push(name);
        text = rest;
    }
    names.sort_unstable();
    names
}

fn pack<'a>(sources: &[&'a str], target_os: &str, target_arch: &str) -> io::Result<Pack<'a>> {
    let raw: Vec<_> = sources.iter().map(|s| parse(s)).collect();
    let mut selected = vec![Entries::new(); sources.len()];
    let mut scoped_names = BTreeSet::new();
    let mut contracts = BTreeMap::new();
    // Validate every qualifier before selecting a target, including typos in
    // another OS's block. Only explicitly scoped sources require full parity.
    for key in catalog_keys(&raw) {
        let (scope, logical) = split_scope(key)?;
        if scope.is_none() {
            for (src, dest) in raw.iter().zip(&mut selected) {
                if let Some(&value) = src.get(key) {
                    dest.insert(key, value);
                }
            }
            continue;
        }
        scoped_names.insert(logical);
        for (i, src) in raw.iter().enumerate() {
            let value = src.get(key).ok_or_else(|| {
                io_error(format!(
                    "missing {key} in locale {}",
                    LOCALE_CODES.get(i).unwrap_or(&"?")
                ))
            })?;
            let signature = parameters(value);
            if contracts
                .entry(logical)
                .or_insert_with(|| signature.clone())
                != &signature
                || src
                    .get(logical)
                    .is_some_and(|shared| parameters(shared) != signature)
            {
                return Err(io_error(format!(
                    "placeholder mismatch in {key} ({})",
                    LOCALE_CODES.get(i).unwrap_or(&"?")
                )));
            }
        }
    }
    // Select by Cargo's target, not the build host. More specific values override OS and shared values.
    let specific = (target_os == "windows" && target_arch == "aarch64").then_some("windows-arm64");
    for selected_scope in [Some(target_os), specific].into_iter().flatten() {
        for (src, dest) in raw.iter().zip(&mut selected) {
            for (&key, &value) in src.range("@"..).take_while(|(key, _)| key.starts_with('@')) {
                let (scope, logical) = split_scope(key)?;
                if scope == Some(selected_scope) {
                    dest.insert(logical, value);
                }
            }
        }
    }
    scoped_names.retain(|key| !selected.iter().any(|locale| locale.contains_key(key)));
    Ok(Pack {
        bytes: encode(&selected)?,
        excluded: scoped_names,
    })
}

/// Encode the effective target catalogs without generating Rust code.
///
/// Layout (all integers little-endian):
///
/// - header, 32 bytes: magic, key count, locale count, part count, pool offset,
///   pool length, reserved (must be zero);
/// - keys, 3 bytes each: offset of the NUL-terminated key in the pool, sorted by
///   key text so the runtime can binary-search;
/// - values, 7 bytes each: text pool offset, first part index, part count. A
///   text offset of `OFFSET_SENTINEL` marks an absent translation;
/// - parts, 6 bytes each: placeholder-name pool offset and placeholder byte
///   offset inside the value text;
/// - pool: deduplicated UTF-8 strings, each terminated by a NUL byte.
fn encode(catalogs: &[Entries<'_>]) -> io::Result<Vec<u8>> {
    let keys = catalog_keys(catalogs);
    let key_count = as_u32(keys.len(), "key count")?;
    let locale_count = as_u32(catalogs.len(), "locale count")?;
    let mut pool = Vec::new();
    let mut pool_index = BTreeMap::new();
    let key_records = encode_keys(&keys, &mut pool, &mut pool_index)?;
    let (value_records, part_records) = encode_values(catalogs, &keys, &mut pool, &mut pool_index)?;
    let key_bytes = record_section_len(keys.len(), KEY_RECORD_LEN, key_records.len(), "key")?;
    let value_count = checked_mul(keys.len(), catalogs.len(), "value count")?;
    let value_bytes =
        record_section_len(value_count, VALUE_RECORD_LEN, value_records.len(), "value")?;
    let part_count = part_records.len() / PART_RECORD_LEN;
    let parts_bytes = record_section_len(part_count, PART_RECORD_LEN, part_records.len(), "parts")?;
    let pool_offset = checked_add(
        checked_add(
            checked_add(HEADER_LEN, key_bytes, "catalog layout")?,
            value_bytes,
            "catalog layout",
        )?,
        parts_bytes,
        "catalog layout",
    )?;
    let pool_len = pool.len();
    if pool_len > OFFSET_SENTINEL as usize {
        return Err(io_error("string pool exceeds the 24-bit offset range"));
    }
    let total_len = checked_add(pool_offset, pool_len, "catalog length")?;
    let mut output = Vec::new();
    output
        .try_reserve(total_len)
        .map_err(|error| io_error(format!("failed to reserve catalog buffer: {error}")))?;
    output.extend_from_slice(MAGIC);
    push_u32(&mut output, key_count);
    push_u32(&mut output, locale_count);
    push_u32(&mut output, as_u32(part_count, "part count")?);
    push_u32(&mut output, as_u32(pool_offset, "pool offset")?);
    push_u32(&mut output, as_u32(pool_len, "pool length")?);
    push_u32(&mut output, 0);
    output.extend_from_slice(&key_records);
    output.extend_from_slice(&value_records);
    output.extend_from_slice(&part_records);
    output.extend_from_slice(&pool);
    Ok(output)
}

fn encode_keys<'a>(
    keys: &[&'a str],
    pool: &mut Vec<u8>,
    pool_index: &mut BTreeMap<&'a str, u32>,
) -> io::Result<Vec<u8>> {
    let mut records = Vec::new();
    for &key in keys {
        let offset = intern(key, pool, pool_index)?;
        push_u24(&mut records, offset);
    }
    Ok(records)
}

fn encode_values<'a>(
    catalogs: &[BTreeMap<&'a str, &'a str>],
    keys: &[&'a str],
    pool: &mut Vec<u8>,
    pool_index: &mut BTreeMap<&'a str, u32>,
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut value_records = Vec::new();
    let mut part_records = Vec::new();
    let mut part_count = 0usize;
    for catalog in catalogs {
        for key in keys {
            let Some(&text) = catalog.get(*key) else {
                push_u24(&mut value_records, OFFSET_SENTINEL);
                push_u24(&mut value_records, 0);
                value_records.push(0);
                continue;
            };
            let text_offset = intern(text, pool, pool_index)?;
            let first_part = as_u24(part_count, "part index")?;
            let value_part_count =
                append_parts(text, &mut part_records, &mut part_count, pool, pool_index)?;
            push_u24(&mut value_records, text_offset);
            push_u24(&mut value_records, first_part);
            value_records.push(value_part_count);
        }
    }
    Ok((value_records, part_records))
}

fn locale_paths(manifest_dir: &Path) -> Vec<PathBuf> {
    LOCALE_CODES
        .iter()
        .map(|code| {
            manifest_dir
                .join("assets")
                .join("locales")
                .join(format!("{code}.lang"))
        })
        .collect()
}

fn locale_extra_paths(manifest_dir: &Path) -> Vec<PathBuf> {
    LOCALE_CODES
        .iter()
        .map(|code| {
            manifest_dir
                .join("assets")
                .join("locales")
                .join("extra")
                .join(format!("{code}.lang"))
        })
        .collect()
}

fn parse(source: &str) -> BTreeMap<&str, &str> {
    let mut entries = BTreeMap::new();
    for line in source.lines().map(str::trim) {
        if line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let Some((key, text)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() {
            continue;
        }
        entries.insert(key, text.trim());
    }
    entries
}

fn catalog_keys<'a>(catalogs: &[BTreeMap<&'a str, &'a str>]) -> Vec<&'a str> {
    catalogs
        .iter()
        .flat_map(|catalog| catalog.keys().copied())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn intern<'a>(
    value: &'a str,
    pool: &mut Vec<u8>,
    pool_index: &mut BTreeMap<&'a str, u32>,
) -> io::Result<u32> {
    if value.as_bytes().contains(&0) {
        return Err(io_error("language string contains a NUL byte"));
    }
    if let Some(&offset) = pool_index.get(value) {
        return Ok(offset);
    }
    let offset = as_u24(pool.len(), "string pool offset")?;
    pool.extend_from_slice(value.as_bytes());
    pool.push(0);
    pool_index.insert(value, offset);
    Ok(offset)
}

fn append_parts<'a>(
    text: &'a str,
    records: &mut Vec<u8>,
    total_count: &mut usize,
    pool: &mut Vec<u8>,
    pool_index: &mut BTreeMap<&'a str, u32>,
) -> io::Result<u8> {
    let first_count = *total_count;
    let mut remaining = text;
    while let Some(open) = remaining.find("{{") {
        // find() matched both delimiter bytes, so these slices stay in the input.
        let after_open = &remaining[open + 2..];
        let Some(close) = after_open.find("}}") else {
            break;
        };
        let name = &after_open[..close];
        let name_start = text.len() - remaining.len() + open + 2;
        let name_offset = intern(name, pool, pool_index)?;
        push_u24(records, name_offset);
        push_u24(records, as_u24(name_start, "placeholder offset")?);
        *total_count = total_count
            .checked_add(1)
            .ok_or_else(|| io_error("part count overflow"))?;
        remaining = &after_open[close + 2..];
    }
    let value_part_count = total_count
        .checked_sub(first_count)
        .ok_or_else(|| io_error("part count underflow"))?;
    u8::try_from(value_part_count).map_err(|_| io_error("value has more than 255 placeholders"))
}

fn write_if_changed(path: &Path, bytes: &[u8]) -> io::Result<()> {
    match fs::read(path) {
        Ok(existing) if existing == bytes => Ok(()),
        Ok(_) => fs::write(path, bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => fs::write(path, bytes),
        Err(error) => Err(error),
    }
}

fn push_u24(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend_from_slice(&value.to_le_bytes()[..3]);
}

fn push_u32(bytes: &mut Vec<u8>, value: u32) {
    bytes.extend_from_slice(&value.to_le_bytes());
}

fn as_u24(value: usize, field: &str) -> io::Result<u32> {
    let value = as_u32(value, field)?;
    if value >= OFFSET_SENTINEL {
        return Err(io_error(format!(
            "{field} collides with the 24-bit missing-value marker"
        )));
    }
    Ok(value)
}

fn as_u32(value: usize, field: &str) -> io::Result<u32> {
    u32::try_from(value).map_err(|_| io_error(format!("{field} exceeds u32")))
}

fn record_section_len(
    record_count: usize,
    record_len: usize,
    actual_len: usize,
    section: &str,
) -> io::Result<usize> {
    let expected_len = checked_mul(record_count, record_len, "record section length")?;
    if expected_len != actual_len {
        return Err(io_error(format!("{section} section length mismatch")));
    }
    Ok(expected_len)
}

fn checked_add(left: usize, right: usize, field: &str) -> io::Result<usize> {
    left.checked_add(right)
        .ok_or_else(|| io_error(format!("{field} overflow")))
}

fn checked_mul(left: usize, right: usize, field: &str) -> io::Result<usize> {
    left.checked_mul(right)
        .ok_or_else(|| io_error(format!("{field} overflow")))
}

fn io_error(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(sources: &[&str]) -> io::Result<Vec<u8>> {
        Ok(pack(sources, "linux", "x86_64")?.bytes)
    }
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn read_u32(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().expect("u32"))
    }

    fn read_u24(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes([bytes[offset], bytes[offset + 1], bytes[offset + 2], 0])
    }

    fn pool_text(bytes: &[u8], pool_offset: usize, offset: u32) -> &str {
        let start = pool_offset + offset as usize;
        let length = bytes[start..]
            .iter()
            .position(|byte| *byte == 0)
            .expect("NUL-terminated pool string");
        std::str::from_utf8(&bytes[start..start + length]).expect("UTF-8 pool")
    }

    fn values_offset(bytes: &[u8]) -> usize {
        HEADER_LEN + read_u32(bytes, 8) as usize * KEY_RECORD_LEN
    }

    fn parts_offset(bytes: &[u8]) -> usize {
        values_offset(bytes)
            + read_u32(bytes, 8) as usize * read_u32(bytes, 12) as usize * VALUE_RECORD_LEN
    }

    fn value<'a>(bytes: &'a [u8], key: &str, locale: usize) -> Option<&'a str> {
        let count = read_u32(bytes, 8) as usize;
        let pool = read_u32(bytes, 20) as usize;
        let index = (0..count).find(|i| {
            pool_text(
                bytes,
                pool,
                read_u24(bytes, HEADER_LEN + i * KEY_RECORD_LEN),
            ) == key
        })?;
        let offset = read_u24(
            bytes,
            values_offset(bytes) + (locale * count + index) * VALUE_RECORD_LEN,
        );
        (offset != OFFSET_SENTINEL).then(|| pool_text(bytes, pool, offset))
    }

    #[test]
    fn scopes_select_by_target_not_by_host_or_sentence_contents() {
        let source = "shared=Windows and Linux\n@windows.launch=WIN-ONLY\n@linux.launch=LINUX-ONLY\n@macos.launch=MAC-ONLY\n@linux.deps=WINE-ONLY\n@linux.dialog=override {{name}}\ndialog=shared {{name}}\n";
        for (os, expected) in [
            ("windows", Some("WIN-ONLY")),
            ("linux", Some("LINUX-ONLY")),
            ("macos", Some("MAC-ONLY")),
            ("freebsd", None),
        ] {
            let result = pack(&[source; 5], os, "x86_64").unwrap();
            for locale in 0..5 {
                assert_eq!(
                    value(&result.bytes, "shared", locale),
                    Some("Windows and Linux")
                );
                assert_eq!(value(&result.bytes, "launch", locale), expected);
                assert_eq!(
                    value(&result.bytes, "deps", locale),
                    (os == "linux").then_some("WINE-ONLY")
                );
                assert_eq!(
                    value(&result.bytes, "dialog", locale),
                    Some(if os == "linux" {
                        "override {{name}}"
                    } else {
                        "shared {{name}}"
                    })
                );
            }
            assert_eq!(result.excluded.contains("launch"), expected.is_none());
            assert_eq!(result.excluded.contains("deps"), os != "linux");
            assert!(!result.bytes.windows(6).any(|s| s == b"@linux"));
            if os != "linux" {
                assert!(!result.bytes.windows(9).any(|s| s == b"WINE-ONLY"));
            }
            assert_eq!(
                result.bytes,
                pack(&[source; 5], os, "x86_64").unwrap().bytes
            );
        }
    }

    #[test]
    fn architecture_override_has_precedence_and_does_not_affect_other_targets() {
        let source = "label=shared\n@windows-arm64.label=arm\n@windows.label=windows";
        for (os, arch, expected) in [
            ("windows", "aarch64", "arm"),
            ("windows", "x86_64", "windows"),
            ("linux", "aarch64", "shared"),
        ] {
            let output = pack(&[source; 5], os, arch).unwrap();
            assert_eq!(value(&output.bytes, "label", 0), Some(expected));
        }
    }

    #[test]
    fn invalid_or_incomplete_scopes_do_not_silently_fall_back() {
        for k in [
            "@linuz.prompt",
            "@linux",
            "@windows.",
            "@.bad",
            "@linux.bad key",
        ] {
            assert!(pack(&[&format!("{k}=x")], "windows", "x86_64").is_err());
        }
        assert!(pack(&["@linux.key=hi", ""], "windows", "x86_64").is_err());
        assert!(
            pack(
                &["@linux.key={{a}}", "@linux.key={{b}}"],
                "windows",
                "x86_64"
            )
            .is_err()
        );
        assert!(pack(&["@linux.key={{a}}\nkey={{b}}"], "linux", "x86_64").is_err());
        assert!(pack(&["@linux.key={{a}}\n@windows.key={{b}}"], "linux", "x86_64").is_err());
    }

    #[test]
    fn repository_catalog_preserves_languages_and_shared_keys_for_each_target() {
        // Run from the checkout (also the working directory in CI).
        let root = Path::new(".");
        let sources: Vec<_> = locale_paths(root)
            .into_iter()
            .zip(locale_extra_paths(root))
            .map(|(main, extra)| {
                let mut source = fs::read_to_string(main).unwrap();
                source.push('\n');
                if extra.is_file() {
                    source.push_str(&fs::read_to_string(extra).unwrap());
                }
                source
            })
            .collect();
        let sources: Vec<_> = sources.iter().map(String::as_str).collect();
        let raw: Vec<_> = sources.iter().map(|s| parse(s)).collect();
        for (os, arch) in [
            ("windows", "x86_64"),
            ("windows", "aarch64"),
            ("linux", "aarch64"),
            ("linux", "x86_64"),
            ("macos", "aarch64"),
            ("freebsd", "x86_64"),
        ] {
            let packed = pack(&sources, os, arch).expect("valid real catalog");
            assert_eq!(read_u32(&packed.bytes, 12), 5);
            let arm_windows = os == "windows" && arch == "aarch64";
            for (i, source) in raw.iter().enumerate() {
                for (&key, &text) in source
                    .iter()
                    .filter(|(key, _)| key.starts_with("@windows-arm64."))
                {
                    let logical = key.trim_start_matches("@windows-arm64.");
                    assert_eq!(
                        value(&packed.bytes, logical, i),
                        arm_windows.then_some(text),
                        "{os}-{arch}:{logical}"
                    );
                    assert_eq!(packed.excluded.contains(logical), !arm_windows);
                }
                assert_eq!(
                    value(&packed.bytes, "LaunchPrereq.emulation.documentation", i).is_some(),
                    os == "windows"
                );
                for shared in [
                    "common.cancel",
                    "UwpSafety.cancel_launch",
                    "MapViewer.candidate_windows",
                ] {
                    assert_eq!(value(&packed.bytes, shared, i), source.get(shared).copied());
                }
                for key in ["LinuxRuntime.setup_title", "Settings.proton_gdk.ready"] {
                    let expected =
                        (os == "linux").then(|| source[format!("@linux.{key}").as_str()]);
                    assert_eq!(value(&packed.bytes, key, i), expected);
                }
                let onboarding_key = format!("@{os}.Settings.onboarding.description");
                assert_eq!(
                    value(&packed.bytes, "Settings.onboarding.description", i),
                    source.get(onboarding_key.as_str()).copied()
                );
                for key in ["UwpBackup.tool_title", "UwpSafety.checking_title"] {
                    assert_eq!(
                        value(&packed.bytes, key, i),
                        if os == "windows" {
                            Some(source[format!("@windows.{key}").as_str()])
                        } else {
                            None
                        }
                    );
                }
            }
            println!(
                "{os}-{arch}: {} keys, {} excluded, {} bytes",
                read_u32(&packed.bytes, 8),
                packed.excluded.len(),
                packed.bytes.len()
            );
        }
    }

    #[test]
    fn encoding_is_deterministic_and_sorted() {
        let sources = ["b=二\na=一\n", "c=三\na=一\n"];
        let first = encode(&sources).expect("encode");
        assert_eq!(first, encode(&sources).expect("repeat encode"));
        assert_eq!(&first[..8], MAGIC);
        assert_eq!(read_u32(&first, 8), 3);
        assert_eq!(read_u32(&first, 12), 2);
        let pool_offset = read_u32(&first, 20) as usize;
        let first_key = read_u24(&first, HEADER_LEN);
        let second_key = read_u24(&first, HEADER_LEN + KEY_RECORD_LEN);
        assert_eq!(pool_text(&first, pool_offset, first_key), "a");
        assert_eq!(pool_text(&first, pool_offset, second_key), "b");
        assert_eq!(read_u32(&first, 16), 0);
        assert_eq!(read_u32(&first, 28), 0);
        assert_eq!(read_u32(&first, 24) as usize + pool_offset, first.len());
        assert_eq!(first.last(), Some(&0));
    }

    #[test]
    fn missing_values_and_different_key_sets_are_encoded() {
        let bytes = encode(&["only_a=A\nshared=S", "only_b=B\nshared=S"]).expect("encode");
        let pool_offset = read_u32(&bytes, 20) as usize;
        let key_count = read_u32(&bytes, 8) as usize;
        assert_eq!(key_count, 3);
        let values = values_offset(&bytes);
        let only_b_missing_value = values + VALUE_RECORD_LEN;
        let only_a_missing_value = values + VALUE_RECORD_LEN * 3;
        let only_b_present_value = values + VALUE_RECORD_LEN * 4;
        assert_eq!(read_u24(&bytes, only_b_missing_value), OFFSET_SENTINEL);
        assert_eq!(read_u24(&bytes, only_a_missing_value), OFFSET_SENTINEL);
        assert_ne!(read_u24(&bytes, only_b_present_value), OFFSET_SENTINEL);
        assert_eq!(read_u32(&bytes, 16), 0);
        assert_eq!(
            pool_offset,
            values + key_count * read_u32(&bytes, 12) as usize * VALUE_RECORD_LEN
        );
    }

    #[test]
    fn duplicate_keys_keep_the_last_value() {
        let bytes = encode(&["# comment\n// comment\nbad line\n =ignored\nkey=old\nkey=新\n"])
            .expect("encode");
        assert_eq!(read_u32(&bytes, 8), 1);
        let pool_offset = read_u32(&bytes, 20) as usize;
        let value_offset = values_offset(&bytes);
        assert_eq!(
            pool_text(&bytes, pool_offset, read_u24(&bytes, value_offset)),
            "新"
        );
    }

    #[test]
    fn unicode_placeholders_repeat_argument_indices_and_skip_unclosed() {
        let bytes = encode(&["msg=雪{{值}}/{{值}}/{{二}} {{未闭\n"]).expect("encode");
        assert_eq!(read_u32(&bytes, 8), 1);
        assert_eq!(read_u32(&bytes, 16), 3);
        let pool_offset = read_u32(&bytes, 20) as usize;
        let values = values_offset(&bytes);
        assert_eq!(read_u24(&bytes, values + 3), 0);
        assert_eq!(bytes[values + 6], 3);
        let parts = parts_offset(&bytes);
        let first_name = read_u24(&bytes, parts);
        let first_start = read_u24(&bytes, parts + 3);
        assert_eq!(first_start, "雪{{".len() as u32);
        assert_eq!(pool_text(&bytes, pool_offset, first_name), "值");
        let third_start = read_u24(&bytes, parts + PART_RECORD_LEN * 2 + 3);
        assert_eq!(third_start, "雪{{值}}/{{值}}/{{".len() as u32);
        let third_name = read_u24(&bytes, parts + PART_RECORD_LEN * 2);
        assert_eq!(pool_text(&bytes, pool_offset, third_name), "二");
    }

    #[test]
    fn pool_deduplicates_strings_and_terminates_every_entry() {
        let bytes = encode(&["b=同\nc=同\n", "a=同\n"]).expect("encode");
        let pool_offset = read_u32(&bytes, 20) as usize;
        let pool = &bytes[pool_offset..];
        assert_eq!(pool, "a\0b\0c\0同\0".as_bytes());
        let key_count = read_u32(&bytes, 8) as usize;
        assert_eq!(key_count, 3);
    }

    #[test]
    fn identical_output_is_not_rewritten() {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!("bmcbl-locales-{suffix}"));
        fs::create_dir(&directory).expect("create test directory");
        let path = directory.join("locales.bin");
        let bytes = encode(&["key=value"]).expect("encode");
        fs::write(&path, &bytes).expect("seed output");
        fs::File::options()
            .write(true)
            .open(&path)
            .expect("open output")
            .set_times(
                fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(946_684_800)),
            )
            .expect("set old timestamp");
        let modified = fs::metadata(&path)
            .expect("metadata")
            .modified()
            .expect("timestamp");
        write_if_changed(&path, &bytes).expect("unchanged output");
        assert_eq!(fs::read(&path).expect("read output"), bytes);
        assert_eq!(
            fs::metadata(&path)
                .expect("metadata")
                .modified()
                .expect("timestamp"),
            modified
        );
        fs::remove_file(&path).expect("remove output");
        fs::remove_dir(&directory).expect("remove test directory");
    }
}
