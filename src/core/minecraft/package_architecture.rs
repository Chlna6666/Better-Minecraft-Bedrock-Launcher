use serde::{Deserialize, Serialize};

/// An architecture declared by the catalog or an inspected package, not the
/// architecture of the launcher process itself.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PackageArchitecture {
    X86,
    X64,
    Arm32,
    Arm64,
    #[default]
    Unknown,
}

impl PackageArchitecture {
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "x86" | "i386" | "i686" => Self::X86,
            "x64" | "amd64" | "x86_64" => Self::X64,
            "arm" | "arm32" | "armnt" | "armv7" => Self::Arm32,
            "arm64" | "aarch64" => Self::Arm64,
            _ => Self::Unknown,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::X86 => "x86",
            Self::X64 => "x64",
            Self::Arm32 => "ARM32",
            Self::Arm64 => "ARM64",
            Self::Unknown => "—",
        }
    }

    #[cfg(windows)]
    const fn suffix(self) -> &'static str {
        match self {
            Self::X86 => "x86",
            Self::X64 => "x64",
            Self::Arm32 => "arm32",
            Self::Arm64 => "arm64",
            Self::Unknown => "unknown",
        }
    }

    #[cfg(windows)]
    const fn machine(self) -> u16 {
        match self {
            Self::X86 => 0x014c,
            Self::X64 => 0x8664,
            Self::Arm32 => 0x01c4,
            Self::Arm64 => 0xaa64,
            Self::Unknown => 0,
        }
    }

    #[cfg(windows)]
    const fn from_machine(machine: u16) -> Self {
        match machine {
            0x014c => Self::X86,
            0x8664 => Self::X64,
            0x01c4 => Self::Arm32,
            0xaa64 => Self::Arm64,
            _ => Self::Unknown,
        }
    }
}

/// OS user-mode architecture capability only; not a game, GPU or Mod test.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Compatibility {
    Native,
    Emulated,
    Unsupported,
    #[default]
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PrismStatus {
    #[default]
    NotApplicable,
    Ready,
    Legacy,
    NeedsWindowsUpdate,
    Unsupported,
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ArchitectureRequirement {
    pub package: PackageArchitecture,
    pub compatibility: Compatibility,
    pub prism: PrismStatus,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SystemCapabilities {
    native: PackageArchitecture,
    x86: Option<bool>,
    x64: Option<bool>,
    arm32: Option<bool>,
    arm64: Option<bool>,
    build: Option<u32>,
}

impl SystemCapabilities {
    pub(crate) fn classify(self, package: PackageArchitecture) -> Compatibility {
        use PackageArchitecture::{Arm32, Arm64, Unknown, X64, X86};
        if package == Unknown || self.native == Unknown {
            return Compatibility::Unknown;
        }
        if self.native == package {
            return Compatibility::Native;
        }

        match match package {
            X86 => self.x86,
            X64 => self.x64,
            Arm32 => self.arm32,
            Arm64 => self.arm64,
            Unknown => None,
        } {
            Some(true) => Compatibility::Emulated,
            Some(false) => Compatibility::Unsupported,
            None => Compatibility::Unknown,
        }
    }

    fn requirement(self, package: PackageArchitecture) -> ArchitectureRequirement {
        use Compatibility::{Emulated, Native, Unsupported, Unknown};
        let compatibility = self.classify(package);
        let prism = if self.native != PackageArchitecture::Arm64 || compatibility == Native
            || package == PackageArchitecture::Arm32
        {
            PrismStatus::NotApplicable
        } else {
            match (compatibility, self.build) {
                (Emulated, Some(build)) if build >= 26100 => PrismStatus::Ready,
                (Emulated, Some(_)) => PrismStatus::Legacy,
                (Unsupported, Some(build)) if build < 26100 => PrismStatus::NeedsWindowsUpdate,
                (Unsupported, _) => PrismStatus::Unsupported,
                (Unknown, _) | (Emulated, None) => PrismStatus::Unknown,
                _ => PrismStatus::NotApplicable,
            }
        };
        ArchitectureRequirement { package, compatibility, prism }
    }
}

pub(crate) fn capabilities() -> SystemCapabilities {
    #[cfg(windows)]
    {
        static CAPABILITIES: std::sync::OnceLock<SystemCapabilities> = std::sync::OnceLock::new();
        *CAPABILITIES.get_or_init(windows_capability::query)
    }
    #[cfg(not(windows))]
    {
        SystemCapabilities::default()
    }
}

pub fn host_architecture() -> PackageArchitecture {
    capabilities().native
}

#[cfg(windows)]
pub(crate) fn process_architecture() -> PackageArchitecture {
    PackageArchitecture::parse(std::env::consts::ARCH)
}

/// The old remote-thread and startup-context injection paths have only been
/// supported on native x64 Windows. The modern static import path does not
/// need this restriction, since the game loader resolves its own imports.
#[cfg(windows)]
pub(crate) fn remote_injection_supported() -> bool {
    host_architecture() == PackageArchitecture::X64
        && process_architecture() == PackageArchitecture::X64
}

#[cfg(windows)]
pub(crate) fn remote_target_is_x64(process: windows::Win32::Foundation::HANDLE) -> bool {
    remote_injection_supported() && windows_capability::native_x64_process(process)
}

pub fn compatibility(package: PackageArchitecture) -> Compatibility {
    capabilities().classify(package)
}

pub(crate) fn catalog_cache_key() -> String {
    format!("{:?}", capabilities())
}

pub(crate) fn catalog_stem(version: &str, arch: PackageArchitecture) -> String {
    #[cfg(windows)]
    if capabilities().native == PackageArchitecture::Arm64 || arch != PackageArchitecture::X64 {
        return format!("{version}-{}", arch.suffix());
    }
    let _ = arch;
    version.to_owned()
}

#[cfg(windows)]
pub fn inspect_instance(path: &std::path::Path) -> ArchitectureRequirement {
    capabilities().requirement(windows_capability::inspect_package(path))
}

#[cfg(all(windows, target_arch = "aarch64"))]
pub fn open_windows_update() -> Result<(), String> {
    windows_capability::open_windows_update()
}

#[cfg(windows)]
pub(crate) fn inspect_executable(path: &std::path::Path) -> PackageArchitecture {
    crate::utils::windows_pe::inspect_path(path)
        .ok()
        .filter(|image| !image.dll && !image.hybrid)
        .map(|image| PackageArchitecture::from_machine(image.machine))
        .unwrap_or_default()
}

#[cfg(windows)]
pub(crate) fn inspect_dll(path: &std::path::Path) -> PackageArchitecture {
    crate::utils::windows_pe::inspect_path(path)
        .ok()
        .filter(|image| image.dll && !image.hybrid)
        .map(|image| PackageArchitecture::from_machine(image.machine))
        .unwrap_or_default()
}

#[cfg(windows)]
pub(crate) fn find_game_executable(path: &std::path::Path) -> Option<std::path::PathBuf> {
    windows_capability::find_game_executable(path)
}

#[cfg(windows)]
#[expect(unsafe_code, reason = "read-only Windows architecture probes use documented native APIs")]
mod windows_capability {
    use super::*;
    use std::io::Read;
    use std::path::{Component, Path, PathBuf};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    use windows::Win32::System::SystemInformation::{
        GetNativeSystemInfo, OSVERSIONINFOW, SYSTEM_INFO,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, IsWow64Process};
    use windows::core::{PCSTR, w};

    pub(super) fn query() -> SystemCapabilities {
        let build = windows_build();
        let kernel = unsafe { GetModuleHandleW(w!("kernel32.dll")) }.ok();
        // Both WOW64 architecture APIs appeared in Windows 10 version 1709.
        // Older supported systems must not fail to load on a missing import.
        type IsWow64Process2Fn = unsafe extern "system" fn(HANDLE, *mut u16, *mut u16) -> i32;
        type GuestSupportedFn = unsafe extern "system" fn(u16, *mut i32) -> i32;
        let native_query = kernel.and_then(|kernel| unsafe {
            GetProcAddress(kernel, PCSTR(b"IsWow64Process2\0".as_ptr()))
                .map(|entry| std::mem::transmute::<unsafe extern "system" fn() -> isize, IsWow64Process2Fn>(entry))
        });
        let native = match native_query {
            Some(query) => {
                let (mut process, mut native) = (0u16, 0u16);
                if unsafe { query(GetCurrentProcess(), &mut process, &mut native) } == 0 {
                    PackageArchitecture::Unknown
                } else { PackageArchitecture::from_machine(native) }
            }
            None if build.is_some_and(|build| build < 16299) => {
                // Pre-Windows-on-ARM systems can use this documented legacy
                // native CPU query. On new ARM systems it can report the
                // emulated CPU, so do not fall back to it there.
                let mut info = SYSTEM_INFO::default();
                unsafe { GetNativeSystemInfo(&mut info) };
                match unsafe { info.Anonymous.Anonymous.wProcessorArchitecture.0 } {
                    0 => PackageArchitecture::X86,
                    9 => PackageArchitecture::X64,
                    5 => PackageArchitecture::Arm32,
                    12 => PackageArchitecture::Arm64,
                    _ => PackageArchitecture::Unknown,
                }
            }
            _ => PackageArchitecture::Unknown,
        };
        let guest_query = kernel.and_then(|kernel| unsafe {
            GetProcAddress(kernel, PCSTR(b"IsWow64GuestMachineSupported\0".as_ptr()))
                .map(|entry| std::mem::transmute::<unsafe extern "system" fn() -> isize, GuestSupportedFn>(entry))
        });
        // This API was introduced in Windows 11. Dynamically resolve it so
        // Windows 10 does not fail to load the launcher itself.
        type GetMachineAttributes = unsafe extern "system" fn(u16, *mut i32) -> i32;
        let attributes = kernel.and_then(|kernel| unsafe {
            GetProcAddress(kernel, PCSTR(b"GetMachineTypeAttributes\0".as_ptr()))
                .map(|entry| std::mem::transmute::<unsafe extern "system" fn() -> isize, GetMachineAttributes>(entry))
        });

        let guest = |arch: PackageArchitecture| {
            if arch == native {
                return Some(true);
            }
            if let Some(query) = attributes {
                let mut value = 0i32;
                let result = unsafe { query(arch.machine(), &mut value) };
                // MACHINE_ATTRIBUTES::UserEnabled; the other flags do not
                // establish user-mode execution support.
                if result == 0 {
                    return Some(value & 1 != 0);
                }
            }
            // Windows 10 ARM only officially supported x86 emulation, not
            // x64. The WOW64 API is a fallback only if the newer documented
            // query isn't exported.
            let query = guest_query?;
            let mut supported = 0i32;
            let result = unsafe { query(arch.machine(), &mut supported) };
            (result == 0).then_some(supported != 0)
        };
        SystemCapabilities {
            native,
            x86: guest(PackageArchitecture::X86),
            x64: guest(PackageArchitecture::X64),
            arm32: guest(PackageArchitecture::Arm32),
            arm64: guest(PackageArchitecture::Arm64),
            build,
        }
    }

    fn windows_build() -> Option<u32> {
        type RtlGetVersion = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32;
        let ntdll = unsafe { GetModuleHandleW(w!("ntdll.dll")) }.ok()?;
        let entry = unsafe { GetProcAddress(ntdll, PCSTR(b"RtlGetVersion\0".as_ptr())) }?;
        let get_version = unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, RtlGetVersion>(entry)
        };
        let mut version = OSVERSIONINFOW {
            dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        (unsafe { get_version(&mut version) } == 0).then_some(version.dwBuildNumber)
    }

    pub(super) fn native_x64_process(process: HANDLE) -> bool {
        // Only called after the caller established a native x64 host and
        // launcher. Never infer a matching guest process on Windows on Arm.
        type Query = unsafe extern "system" fn(HANDLE, *mut u16, *mut u16) -> i32;
        let query = unsafe { GetModuleHandleW(w!("kernel32.dll")) }.ok().and_then(|kernel| {
            unsafe { GetProcAddress(kernel, PCSTR(b"IsWow64Process2\0".as_ptr())) }
        });
        if let Some(query) = query {
            let query = unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, Query>(query) };
            let (mut machine, mut native) = (0u16, 0u16);
            return unsafe { query(process, &mut machine, &mut native) } != 0
                && machine == 0 && native == PackageArchitecture::X64.machine();
        }
        let mut wow64 = windows::core::BOOL(0);
        unsafe { IsWow64Process(process, &mut wow64) }.is_ok() && !wow64.as_bool()
    }

    fn manifest(path: &Path) -> Option<xmltree::Element> {
        std::fs::File::open(path.join("AppxManifest.xml")).ok().and_then(|file| {
            (file.metadata().ok()?.len() <= 1024 * 1024)
                .then(|| xmltree::Element::parse(file.take(1024 * 1024 + 1)).ok())
                .flatten()
        })
    }

    fn executable(path: &Path, identity: Option<&xmltree::Element>) -> Option<PathBuf> {
        if let Some(manifest) = identity
            && let Some(applications) = manifest.get_child("Applications")
        {
            for node in &applications.children {
                if let Some(app) = node.as_element()
                    && let Some(executable) = app.attributes.get("Executable")
                {
                    let relative = Path::new(executable);
                    if relative.components().all(|part| matches!(part, Component::Normal(_)))
                        && relative.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
                    {
                        let candidate = path.join(relative);
                        if candidate.is_file() {
                            return Some(candidate);
                        }
                    }
                }
            }
        }
        for name in ["Minecraft.Windows.exe", "Minecraft.Universal.exe", "Minecraft.Education.exe"] {
            let candidate = path.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }

    pub(super) fn find_game_executable(path: &Path) -> Option<PathBuf> {
        executable(path, manifest(path).as_ref())
    }

    pub(super) fn inspect_package(path: &Path) -> PackageArchitecture {
        // Only inspect the actual declared game executable or known
        // Minecraft names; never pick another installed program/crash logger.
        let identity = manifest(path);
        if let Some(executable) = executable(path, identity.as_ref())
            && let Ok(image) = crate::utils::windows_pe::inspect_path(&executable)
        {
            return if image.dll || image.hybrid {
                PackageArchitecture::Unknown
            } else {
                PackageArchitecture::from_machine(image.machine)
            };
        }
        // A package manifest may declare an exact architecture even if the
        // installed executable is encrypted or unavailable to this process.
        identity.as_ref()
            .and_then(|manifest| manifest.get_child("Identity"))
            .and_then(|identity| identity.attributes.get("ProcessorArchitecture"))
            .map(|arch| PackageArchitecture::parse(arch))
            .unwrap_or_default()
    }

    #[cfg(target_arch = "aarch64")]
    pub(super) fn open_windows_update() -> Result<(), String> {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;
        use windows::core::PCWSTR;
        let result = unsafe {
            ShellExecuteW(
                Some(HWND::default()), w!("open"), w!("ms-settings:windowsupdate"),
                PCWSTR::null(), PCWSTR::null(), SW_SHOW,
            )
        };
        if result.0 as isize > 32 {
            Ok(())
        } else {
            Err(format!("ShellExecuteW returned {:?}", result))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arm_host(build: u32) -> SystemCapabilities {
        SystemCapabilities { native: PackageArchitecture::Arm64, x86: Some(true),
            x64: Some(true), arm32: Some(false), arm64: Some(true), build: Some(build) }
    }

    #[test]
    fn distinguishes_guest_capabilities_without_assuming_arm32_is_native() {
        let host = arm_host(26100);
        assert_eq!(host.classify(PackageArchitecture::Arm64), Compatibility::Native);
        assert_eq!(host.classify(PackageArchitecture::X64), Compatibility::Emulated);
        assert_eq!(host.classify(PackageArchitecture::Arm32), Compatibility::Unsupported);
        assert_eq!(host.classify(PackageArchitecture::Unknown), Compatibility::Unknown);
        assert_eq!(host.requirement(PackageArchitecture::X64).prism, PrismStatus::Ready);
        assert_eq!(host.requirement(PackageArchitecture::Arm32).prism, PrismStatus::NotApplicable);
    }

    #[test]
    fn legacy_emulation_does_not_require_prism_or_fake_success() {
        let legacy = arm_host(22631);
        assert_eq!(legacy.requirement(PackageArchitecture::X64).prism, PrismStatus::Legacy);
        let missing = SystemCapabilities { x64: Some(false), ..legacy };
        assert_eq!(missing.requirement(PackageArchitecture::X64).prism, PrismStatus::NeedsWindowsUpdate);
        let unknown = SystemCapabilities { x64: None, ..legacy };
        assert_eq!(unknown.classify(PackageArchitecture::X64), Compatibility::Unknown);
    }

    #[test]
    fn x64_native_and_unknown_metadata_are_not_mislabeled() {
        let host = SystemCapabilities { native: PackageArchitecture::X64,
            x86: Some(true), arm64: Some(false), ..Default::default() };
        assert_eq!(host.classify(PackageArchitecture::X64), Compatibility::Native);
        assert_eq!(host.classify(PackageArchitecture::X86), Compatibility::Emulated);
        assert_eq!(host.classify(PackageArchitecture::Arm64), Compatibility::Unsupported);
        assert_eq!(PackageArchitecture::parse("arm"), PackageArchitecture::Arm32);
        assert_eq!(PackageArchitecture::parse("arm64"), PackageArchitecture::Arm64);
        assert_eq!(PackageArchitecture::parse("neutral"), PackageArchitecture::Unknown);
        assert_eq!(host.requirement(PackageArchitecture::X64).prism, PrismStatus::NotApplicable);
    }
}
