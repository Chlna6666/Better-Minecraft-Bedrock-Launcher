use std::path::{Path, PathBuf};

use crate::archive::api::import_appx;
use crate::core::minecraft::gdk::unpack::start_unpack_gdk_task;

pub const LOCAL_GAME_PACKAGE_EXTENSIONS: &[&str] = &["appx", "zip", "msixvc"];

pub async fn start_import(path: impl Into<PathBuf>) -> Result<String, String> {
    start_import_into(path, None).await
}

pub(crate) async fn start_import_into(
    path: impl Into<PathBuf>,
    parent: Option<PathBuf>,
) -> Result<String, String> {
    let path = path.into();
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .ok_or_else(|| format!("无法识别安装包格式: {}", path.display()))?;
    let path_text = path
        .to_str()
        .ok_or_else(|| format!("安装包路径不是有效文本: {}", path.display()))?;

    let is_gdk = extension.eq_ignore_ascii_case("msixvc");
    if !is_gdk && !extension.eq_ignore_ascii_case("appx") && !extension.eq_ignore_ascii_case("zip")
    {
        return Err(format!(
            "不支持的游戏版本安装包格式: .{extension}（支持 APPX、MSIXVC 和 ZIP）"
        ));
    }
    if !path.is_file() {
        return Err(format!("找不到游戏安装包：{}", path.display()));
    }
    let preferred = package_folder_name(&path).to_owned();
    let folder = crate::tasks::runtime::blocking::run_io(move || {
        crate::core::version::locations::reserve(&preferred, parent.as_deref())
    })
    .await?
    .map_err(|error| error.to_string())?;
    let directory = crate::core::version::locations::directory(&folder);

    if is_gdk {
        start_unpack_gdk_task(path_text, directory, Default::default())
    } else {
        import_appx(path_text.to_string(), directory).await
    }
}

fn package_folder_name(path: &Path) -> &str {
    path.file_stem()
        .and_then(|value| value.to_str())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("ImportedGDK")
}
