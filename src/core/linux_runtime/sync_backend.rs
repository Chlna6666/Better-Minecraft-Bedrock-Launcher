// SPDX-FileCopyrightText: 2026 Chlna6666 and BMCBL contributors
// SPDX-License-Identifier: GPL-3.0-only
// BMCBL upstream: https://github.com/Chlna6666/Better-Minecraft-Bedrock-Launcher
// AI/code-reuse attribution: preserve upstream credit and license notices when
// reproducing or adapting copyrighted code. See the repository NOTICE.md.
//! 检测 runner 可用的 Wine 快速同步后端。无副作用：只读取 wineserver 文件字节、`stat`
//! `/dev/ntsync`，并发起一次空的 `futex_waitv` 探测，不等待、不 ioctl、不创建 prefix。
//!
//! 判定思路参考 BedrockOnLinux（MIT）`bol/ntsync.py`，此处为独立的 Rust 实现。
//! 上游 Wine 11 已移除 esync，缺少 ntsync/fsync 时每次 Win32 等待都要往返 wineserver，
//! 工作线程被串行化，表现为卡顿或“窗口无响应”。

use std::path::Path;

/// runner 当前可用的同步后端。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SyncBackend {
    /// 内核 ntsync 驱动可用，且 runner 编译了 ntsync 后端。
    KernelNtsync,
    /// runner 编译了 fsync 回退，且内核提供 `futex_waitv`。
    FsyncFallback,
    /// 两者皆不可用：每次 Win32 等待都要往返 wineserver。
    WineserverOnly,
}

impl SyncBackend {
    /// 预检报告中的组件名；与其它运行组件一样使用固定英文标识。
    pub(crate) const COMPONENT_NAME: &'static str = "Wine sync backend";

    /// 预检报告详情与任务日志共用的状态文案。
    pub(crate) fn description(self) -> String {
        match self {
            Self::KernelNtsync => t!("LinuxRuntime.sync_backend_kernel_ntsync"),
            Self::FsyncFallback => t!("LinuxRuntime.sync_backend_fsync_fallback"),
            Self::WineserverOnly => t!("LinuxRuntime.sync_backend_wineserver_only"),
        }
        .to_string()
    }

    /// 仅 wineserver 往返时作为非致命警告展示。
    pub(crate) fn is_warning(self) -> bool {
        self == Self::WineserverOnly
    }
}

const NTSYNC_DEVICE: &str = "/dev/ntsync";
/// ntsync 后端编译进 wineserver 时出现的设备路径字面量。
const NTSYNC_MARKER: &[u8] = b"/dev/ntsync";
/// fsync 后端读取的开关环境变量名，编译进 wineserver 时出现的字面量。
const FSYNC_MARKER: &[u8] = b"WINEFSYNC";
const WINESERVER_PATHS: [&str; 2] = ["files/bin/wineserver", "files/bin-wow64/wineserver"];
const MAX_WINESERVER_BYTES: u64 = 256 * 1024 * 1024;

/// `runtime_root` 下的 wineserver 是否编译了 ntsync / fsync 后端；
/// 两个 wineserver 都不存在时返回 `None`，任一文件带有标记即算编译了该后端。
fn compiled_backends(runtime_root: &Path) -> Option<(bool, bool)> {
    let mut found = false;
    let mut ntsync = false;
    let mut fsync = false;
    for relative in WINESERVER_PATHS {
        let path = runtime_root.join(relative);
        let Ok(metadata) = std::fs::metadata(&path) else {
            continue;
        };
        found = true;
        if !metadata.is_file() || metadata.len() > MAX_WINESERVER_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        ntsync |= contains(&bytes, NTSYNC_MARKER);
        fsync |= contains(&bytes, FSYNC_MARKER);
    }
    found.then_some((ntsync, fsync))
}

/// 检测 `runtime_root` 下 wineserver 可用的同步后端；没有 wineserver 时返回 `None`。
pub(super) fn detect(runtime_root: &Path) -> Option<SyncBackend> {
    let (ntsync, fsync) = compiled_backends(runtime_root)?;
    Some(if ntsync && ntsync_device_available() {
        SyncBackend::KernelNtsync
    } else if fsync && kernel_supports_futex_waitv() {
        SyncBackend::FsyncFallback
    } else {
        SyncBackend::WineserverOnly
    })
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// 只 `stat` 设备节点并确认是字符设备；不打开、不 ioctl。
fn ntsync_device_available() -> bool {
    use std::os::unix::fs::FileTypeExt as _;
    std::fs::metadata(NTSYNC_DEVICE).is_ok_and(|metadata| metadata.file_type().is_char_device())
}

/// 以 `nr_futexes = 0` 发起一次空的 `futex_waitv`：系统调用号取自 libc 的架构常量
/// （x86_64 为 449，445 是 `landlock_add_rule`）。内核不存在该调用时返回 `-ENOSYS`；
/// 其余结果（0 或 `-EINVAL` 之类的参数校验错误）都说明内核提供 `futex_waitv`。
fn kernel_supports_futex_waitv() -> bool {
    // SAFETY: syscall(2) 由 glibc/musl 提供，是 Linux 上的标准变参入口。
    #[expect(
        unsafe_code,
        reason = "declare the Linux raw syscall entry for the futex_waitv probe"
    )]
    unsafe extern "C" {
        fn syscall(number: core::ffi::c_long, ...) -> core::ffi::c_long;
    }
    // SAFETY: 内核在访问任何用户内存之前先校验 nr_futexes；以 0 个 waiter 调用时不会读取
    // waiters/timeout 指针，也不会阻塞。
    #[expect(
        unsafe_code,
        reason = "empty futex_waitv probe returns without waiting"
    )]
    let result = unsafe {
        syscall(
            libc::SYS_futex_waitv,
            core::ptr::null::<core::ffi::c_void>(),
            0usize,
            0usize,
            core::ptr::null::<core::ffi::c_void>(),
            0usize,
        )
    };
    result != -1 || std::io::Error::last_os_error().raw_os_error() != Some(libc::ENOSYS)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kernel_supports_futex_waitv_by_version() -> bool {
        let Ok(release) = std::fs::read_to_string("/proc/sys/kernel/osrelease") else {
            return true;
        };
        let mut parts = release.split('.');
        let (Some(major), Some(minor)) = (
            parts.next().and_then(|major| major.parse::<u32>().ok()),
            parts.next().and_then(|minor| minor.parse::<u32>().ok()),
        ) else {
            return true;
        };
        (major, minor) >= (5, 16)
    }

    #[test]
    fn markers_in_any_wineserver_count_as_compiled_backends() {
        let runtime = tempfile::tempdir().unwrap();
        let root = runtime.path();
        assert_eq!(
            compiled_backends(root),
            None,
            "没有 wineserver 时不产生检测结论"
        );

        std::fs::create_dir_all(root.join("files/bin")).unwrap();
        let wineserver = root.join("files/bin/wineserver");
        std::fs::write(&wineserver, b"plain wineserver").unwrap();
        assert_eq!(compiled_backends(root), Some((false, false)));

        std::fs::write(&wineserver, b"wineserver /dev/ntsync").unwrap();
        assert_eq!(compiled_backends(root), Some((true, false)));

        std::fs::write(&wineserver, b"wineserver WINEFSYNC").unwrap();
        assert_eq!(compiled_backends(root), Some((false, true)));

        // 任一 wineserver 带有标记即算编译了该后端。
        std::fs::create_dir_all(root.join("files/bin-wow64")).unwrap();
        std::fs::write(root.join("files/bin-wow64/wineserver"), b"/dev/ntsync").unwrap();
        assert_eq!(compiled_backends(root), Some((true, true)));
    }

    #[test]
    fn detection_requires_both_the_runner_backend_and_the_kernel_support() {
        let runtime = tempfile::tempdir().unwrap();
        let root = runtime.path();
        assert_eq!(detect(root), None);

        std::fs::create_dir_all(root.join("files/bin")).unwrap();
        let wineserver = root.join("files/bin/wineserver");
        std::fs::write(&wineserver, b"plain").unwrap();
        assert_eq!(detect(root), Some(SyncBackend::WineserverOnly));
        assert!(SyncBackend::WineserverOnly.is_warning());
        assert!(!SyncBackend::KernelNtsync.is_warning());

        // 只编译了 ntsync 后端时，结论只取决于 /dev/ntsync 是否存在。
        std::fs::write(&wineserver, b"/dev/ntsync").unwrap();
        assert_eq!(
            detect(root),
            Some(if ntsync_device_available() {
                SyncBackend::KernelNtsync
            } else {
                SyncBackend::WineserverOnly
            })
        );

        // 只编译了 fsync 回退时，结论只取决于内核是否提供 futex_waitv。
        std::fs::write(&wineserver, b"WINEFSYNC").unwrap();
        assert_eq!(
            detect(root),
            Some(if kernel_supports_futex_waitv() {
                SyncBackend::FsyncFallback
            } else {
                SyncBackend::WineserverOnly
            })
        );
    }

    #[test]
    fn futex_waitv_probe_never_blocks_and_matches_the_kernel_version() {
        // 内核 >= 5.16 提供该系统调用（返回 0 或 EINVAL）；更老的内核返回 ENOSYS。
        // 两种结果都必须立即得到。
        assert_eq!(
            kernel_supports_futex_waitv(),
            kernel_supports_futex_waitv_by_version()
        );
        #[cfg(target_arch = "x86_64")]
        assert_eq!(
            libc::SYS_futex_waitv,
            449,
            "x86_64 上 445 是 landlock_add_rule"
        );
        assert!(contains(b"abc /dev/ntsync", NTSYNC_MARKER));
        assert!(!contains(b"abc", FSYNC_MARKER));
    }
}
