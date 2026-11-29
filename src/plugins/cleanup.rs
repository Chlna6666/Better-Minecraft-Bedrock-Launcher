//! 插件卸载后的精确清理。
//!
//! 没有常驻线程、没有目录轮询：清理只由生命周期事件触发（原生模块释放、
//! 游戏进程退出、启动恢复），并且只处理 `.bmcbl-plugin-state.toml` 中已持久化
//! 的 `pending_remove` 记录。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use tracing::{debug, warn};

static PLUGINS_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static STARTUP_CLEANUP: OnceLock<()> = OnceLock::new();

/// 由 `PluginRegistry` 在构造时登记；测试可直接调用 `cleanup_plugin`。
pub(crate) fn set_plugins_dir(plugins_dir: PathBuf) {
    if let Ok(mut current) = PLUGINS_DIR.lock() {
        *current = Some(plugins_dir);
    }
}

pub(crate) fn cleanup_all_pending() {
    let Some(plugins_dir) = registered_plugins_dir() else {
        return;
    };
    for plugin_id in crate::plugins::state::pending_remove(&plugins_dir) {
        cleanup_plugin(&plugins_dir, &plugin_id);
    }
}

/// 启动恢复只执行一次；后续清理由原生模块释放和游戏进程退出触发。
pub(crate) fn cleanup_pending_once() {
    if STARTUP_CLEANUP.set(()).is_ok() {
        cleanup_all_pending();
    }
}

pub(crate) fn on_native_released(plugin_id: &str) {
    let Some(plugins_dir) = registered_plugins_dir() else {
        return;
    };
    if crate::plugins::state::is_pending_remove(&plugins_dir, plugin_id) {
        cleanup_plugin(&plugins_dir, plugin_id);
    }
}

pub(crate) fn on_game_exited() {
    cleanup_all_pending();
}

/// 尝试删除一个待卸载插件的根目录；被占用的文件保持原位，记录保留到下次事件。
pub(crate) fn cleanup_plugin(plugins_dir: &Path, plugin_id: &str) -> bool {
    if !crate::plugins::state::is_pending_remove(plugins_dir, plugin_id) {
        return false;
    }
    let root = match crate::plugins::paths::PluginRoot::new(plugins_dir, plugin_id) {
        Ok(root) => root,
        Err(error) => {
            warn!(%plugin_id, %error, "cannot resolve plugin root for cleanup");
            return false;
        }
    };
    match std::fs::remove_dir_all(root.root()) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            debug!(%plugin_id, %error, "plugin cleanup pending until resources are released");
            return false;
        }
    }
    if let Err(error) = crate::plugins::state::remove(plugins_dir, plugin_id) {
        warn!(%plugin_id, %error, "plugin root removed but state entry remains");
        return false;
    }
    true
}

fn registered_plugins_dir() -> Option<PathBuf> {
    PLUGINS_DIR
        .lock()
        .ok()
        .and_then(|plugins_dir| plugins_dir.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_pending_plugin_root_and_state() {
        let base = std::env::temp_dir().join(format!(
            "bmcbl-plugin-cleanup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(base.join("hello-plugin/native")).expect("create plugin");
        std::fs::write(base.join("hello-plugin/plugin.toml"), "").expect("write manifest");
        crate::plugins::state::mark_pending_remove(&base, "hello-plugin").expect("mark pending");

        assert!(cleanup_plugin(&base, "hello-plugin"));
        assert!(!base.join("hello-plugin").exists());
        assert!(!crate::plugins::state::pending_remove(&base).contains("hello-plugin"));

        std::fs::remove_dir_all(&base).expect("cleanup");
    }

    #[test]
    fn clears_pending_state_when_the_root_is_already_gone() {
        let base = std::env::temp_dir().join(format!(
            "bmcbl-plugin-cleanup-busy-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(base.join("hello-plugin")).expect("create plugin");
        crate::plugins::state::mark_pending_remove(&base, "hello-plugin").expect("mark pending");

        std::fs::remove_dir_all(base.join("hello-plugin")).expect("remove root");
        assert!(cleanup_plugin(&base, "hello-plugin"));
        assert!(!crate::plugins::state::pending_remove(&base).contains("hello-plugin"));

        std::fs::remove_dir_all(&base).expect("cleanup");
    }
}
