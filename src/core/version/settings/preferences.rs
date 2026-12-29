//! Non-migrating reads and isolated, typed preference updates for terminal clients.
use super::{
    BMCBL_CONFIG_KEYS, VersionConfig, bmcbl_config_path, normalized_bmcbl_object, read_json_object,
    write_json_atomically,
};
use anyhow::{Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use std::path::Path;

const ROOT_KEYS: [&str; 2] = ["enable_debug_console", "enable_cosmetics"];
fn default_value(key: &str) -> Result<Value> {
    ensure!(
        BMCBL_CONFIG_KEYS.contains(&key) || ROOT_KEYS.contains(&key),
        "不支持的实例设置：{key}"
    );
    Ok(serde_json::to_value(VersionConfig::default())?[key].clone())
}
fn parse(key: &str, text: &str) -> Result<Value> {
    match key {
        "reduce_pixels" => {
            let v: i32 = text.parse()?;
            ensure!(v >= 0, "reduce_pixels 不能小于 0");
            Ok(json!(v))
        }
        "unlock_mouse_hotkey" => {
            let v = text.to_ascii_uppercase();
            ensure!(
                matches!(v.as_str(), "ALT" | "CTRL" | "SHIFT" | "LWIN" | "RWIN"),
                "热键应为 ALT、CTRL、SHIFT、LWIN 或 RWIN"
            );
            Ok(json!(v))
        }
        _ if default_value(key)?.is_boolean() => Ok(json!(
            text.parse::<bool>()
                .map_err(|_| anyhow!("布尔值应为 true 或 false"))?
        )),
        _ => bail!("不支持的设置类型：{key}"),
    }
}
fn check_paths(dir: &Path) -> Result<()> {
    for rel in [
        "config.json",
        "config",
        "config/BMCBL",
        "config/BMCBL/config.json",
        "config/BMCBL/.preferences.lock",
    ] {
        match std::fs::symlink_metadata(dir.join(rel)) {
            Ok(m) => {
                #[cfg(windows)]
                let linked = {
                    use std::os::windows::fs::MetadataExt as _;
                    m.file_attributes() & 0x400 != 0
                };
                #[cfg(not(windows))]
                let linked = m.file_type().is_symlink();
                ensure!(!linked, "拒绝跟随实例设置路径中的链接：{rel}");
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}
fn rows(dir: &Path) -> Result<Vec<Value>> {
    check_paths(dir)?;
    let root = read_json_object(&dir.join("config.json")).map_err(anyhow::Error::msg)?;
    let b = normalized_bmcbl_object(
        read_json_object(&bmcbl_config_path(dir)).map_err(anyhow::Error::msg)?,
    );
    BMCBL_CONFIG_KEYS
        .into_iter()
        .chain(ROOT_KEYS)
        .map(|k| {
            let default = default_value(k)?;
            let value = b.get(k).or_else(|| root.get(k)).unwrap_or(&default);
            let checked = parse(
                k,
                &value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string()),
            )?;
            ensure!(
                checked == *value || (k == "unlock_mouse_hotkey" && value.is_string()),
                "实例设置 {k} 的类型错误"
            );
            Ok(json!({"key":k,"value":value,"default":default}))
        })
        .collect()
}
pub(crate) fn list(dir: &Path) -> Result<Vec<Value>> {
    rows(dir)
}
pub(crate) fn get(dir: &Path, key: &str) -> Result<Value> {
    default_value(key)?;
    rows(dir)?
        .into_iter()
        .find(|r| r["key"] == key)
        .ok_or_else(|| anyhow!("未知设置：{key}"))
}
pub(crate) fn update(dir: &Path, key: &str, text: Option<&str>) -> Result<Value> {
    let default = default_value(key)?;
    let value = match text {
        Some(text) => parse(key, text)?,
        None => default.clone(),
    };
    ensure!(dir.is_dir(), "实例目录不存在");
    check_paths(dir)?;
    let lock_dir = dir.join("config/BMCBL");
    std::fs::create_dir_all(&lock_dir)?;
    let lock = std::fs::File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_dir.join(".preferences.lock"))?;
    lock.lock()?;
    let bp = bmcbl_config_path(dir);
    let existing = read_json_object(&bp).map_err(anyhow::Error::msg)?;
    let path = if BMCBL_CONFIG_KEYS.contains(&key)
        || normalized_bmcbl_object(existing).contains_key(key)
    {
        bp
    } else {
        dir.join("config.json")
    };
    let mut object = read_json_object(&path).map_err(anyhow::Error::msg)?;
    object.insert(key.to_owned(), value.clone());
    write_json_atomically(&path, &object).map_err(anyhow::Error::msg)?;
    Ok(json!({"key":key,"value":value,"default":default}))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sparse_edit_preserves_foreign_fields_and_does_not_migrate_on_read() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let path = bmcbl_config_path(dir);
        std::fs::write(
            dir.join("config.json"),
            r#"{"editor_mode":true,"foreign":{"keep":1}}"#,
        )
        .unwrap();
        assert_eq!(get(dir, "editor_mode").unwrap()["value"], true);
        assert!(!path.exists());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"config":{"other_key":"preserve"}}"#).unwrap();
        assert!(update(dir, "reduce_pixels", Some("-1")).is_err());
        assert!(update(dir, "editor_mode", Some("1")).is_err());
        assert_eq!(update(dir, "editor_mode", None).unwrap()["value"], false);
        assert_eq!(
            read_json_object(&path).unwrap()["config"]["other_key"],
            "preserve"
        );
        assert_eq!(
            read_json_object(&dir.join("config.json")).unwrap()["foreign"]["keep"],
            1
        );
        std::fs::write(&path, "invalid").unwrap();
        assert!(update(dir, "editor_mode", Some("true")).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "invalid");
    }
}
