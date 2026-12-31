//! Resolve a skin's declared base animation at time zero. Never guess a wing
//! pose from the geometry name or run Molang while inspecting a skin pack.
use bedrock_brarchive::{Acceleration, Archive};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) type Rotations = BTreeMap<String, [f32; 3]>;
const MAX_FILE: u64 = 2 * 1024 * 1024;
const MAX_READ: u64 = 16 * 1024 * 1024;

pub(crate) fn rotations(pack: &Path, instance: Option<&Path>, id: &str) -> Option<Rotations> {
    if id.len() > 256 || !id.starts_with("animation.") {
        return None;
    }
    let mut budget = MAX_READ;
    // A definition in the skin's own files overrides a vanilla definition,
    // including when that definition cannot be statically sampled.
    if let Some(clip) = find_clip(pack, id, &mut budget) {
        return initial(&clip);
    }
    let root = instance?.join("data/resource_packs");
    let mut packs: Vec<_> = fs::read_dir(&root)
        .ok()?
        .take(512)
        .flatten()
        .filter_map(|e| {
            if !e.file_type().ok()?.is_dir() {
                return None;
            }
            let name = e.file_name();
            let name = name.to_str()?;
            let version: Vec<u32> = if name == "vanilla" {
                Vec::new()
            } else {
                name.strip_prefix("vanilla_")?
                    .split('.')
                    .map(str::parse)
                    .collect::<Result<_, _>>()
                    .ok()?
            };
            Some((version, e.path()))
        })
        .collect();
    packs.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, p) in packs {
        if let Some(clip) = find_clip(&p, id, &mut budget) {
            return initial(&clip);
        }
    }
    None
}

fn regular(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_file())
}
fn directory(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_dir())
}
fn permitted(n: u64, budget: &mut u64) -> bool {
    if n == 0 || n > MAX_FILE || n > *budget {
        return false;
    }
    *budget -= n;
    true
}
fn extract(buf: &[u8], id: &str) -> Option<Value> {
    let raw = std::str::from_utf8(buf).ok()?;
    if !raw.contains(id) && !raw.contains("\\u") && !raw.contains("\\/") {
        return None;
    }
    let mut root = super::parse_geometry(raw).ok()?;
    root.get_mut("animations")?.as_object_mut()?.remove(id)
}
fn find_clip(root: &Path, id: &str, budget: &mut u64) -> Option<Value> {
    let mut dirs = vec![(root.join("animations"), 0)];
    let mut files: Vec<PathBuf> = Vec::new();
    let mut seen = 0;
    while let Some((dir, depth)) = dirs.pop() {
        if !directory(&dir) {
            continue;
        }
        for e in fs::read_dir(dir).ok()?.flatten() {
            seen += 1;
            if seen > 2048 {
                return None;
            }
            let kind = e.file_type().ok()?;
            if kind.is_dir() && depth < 4 {
                dirs.push((e.path(), depth + 1));
            } else if kind.is_file()
                && e.path()
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("json"))
            {
                files.push(e.path());
            }
        }
    }
    files.sort();
    for f in files {
        if let Ok(m) = fs::metadata(&f)
            && permitted(m.len(), budget)
            && let Ok(b) = fs::read(f)
            && let Some(clip) = extract(&b, id)
        {
            return Some(clip);
        }
    }
    let ardir = root.join("__brarchive");
    let path = ardir.join("animations.brarchive");
    if !directory(&ardir) || !regular(&path) {
        return None;
    }
    let ar = Archive::open(&path, Acceleration::Auto).ok()?;
    let mut buf = Vec::new();
    for e in ar.index().entries().take(2048) {
        if e.name().ends_with(".json")
            && permitted(u64::from(e.len()), budget)
            && ar.read_into(e.name(), &mut buf).ok()?
            && let Some(clip) = extract(&buf, id)
        {
            return Some(clip);
        }
    }
    None
}

fn vector(v: &Value) -> Option<[f32; 3]> {
    let number = |v: &Value| v.as_f64().map(|x| x as f32).filter(|x| x.is_finite());
    if let Some(x) = number(v) {
        return Some([x; 3]);
    }
    let a = v.as_array()?;
    if a.len() != 3 {
        return None;
    }
    Some([number(&a[0])?, number(&a[1])?, number(&a[2])?])
}
fn sample(v: &Value) -> Option<[f32; 3]> {
    if let Some(a) = vector(v) {
        return Some(a);
    }
    let keys = v.as_object()?;
    let mut first = None;
    for (s, k) in keys {
        let t = s
            .parse::<f32>()
            .ok()
            .filter(|t| t.is_finite() && *t >= 0.)?;
        if first.is_none_or(|(old, _)| t < old) {
            first = Some((t, k));
        }
    }
    let (t, k) = first?;
    vector(
        if t == 0. {
            k.get("post").or(k.get("pre"))
        } else {
            k.get("pre").or(k.get("post"))
        }
        .unwrap_or(k),
    )
}
fn initial(clip: &Value) -> Option<Rotations> {
    if clip
        .get("blend_weight")
        .is_some_and(|w| w.as_f64() != Some(1.0))
        || clip.get("anim_time_update").is_some()
    {
        return None;
    }
    let bones = clip.get("bones")?.as_object()?;
    if bones.len() > 1024 {
        return None;
    }
    let mut out = Rotations::new();
    for (name, b) in bones {
        let b = b.as_object()?;
        if b.contains_key("relative_to") {
            return None;
        }
        if let Some(p) = b.get("position")
            && sample(p)? != [0.; 3]
        {
            return None;
        }
        if let Some(s) = b.get("scale")
            && sample(s)? != [1.; 3]
        {
            return None;
        }
        if let Some(r) = b.get("rotation") {
            out.insert(name.clone(), sample(r)?);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn exact_local_id_and_timestamp_not_json_key_order() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir(tmp.path().join("animations")).unwrap();
        fs::write(tmp.path().join("animations/odd.json"),json!({"animations":{"animation.wing.idle":{
            "bones":{"rightWing":{"rotation":{"1.0":[0,0,5],"0.0":{"pre":[0,0,2],"post":[0,0,35]}}},"leftWing":{"rotation":[0,0,-35]}}
        }}}).to_string()).unwrap();
        let res = rotations(tmp.path(), None, "animation.wing.idle").unwrap();
        assert_eq!(res["rightWing"], [0., 0., 35.]);
        assert_eq!(res["leftWing"], [0., 0., -35.]);
        assert!(rotations(tmp.path(), None, "animation.wing.flight").is_none());
    }
    #[test]
    fn dynamic_or_unimplemented_channels_never_fabricate_a_pose() {
        assert!(initial(&json!({"bones":{"wing":{"rotation":["query.foo",0,0]}}})).is_none());
        assert!(
            initial(&json!({"bones":{"wing":{"rotation":[0,0,10],"position":[1,0,0]}}})).is_none()
        );
        assert!(initial(&json!({"bones":{"wing":{"scale":[1,2,1]}}})).is_none());
    }
}
