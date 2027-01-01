#![expect(unsafe_code, reason = "Loading explicitly approved native libraries and validating C ABI tables requires unsafe FFI")]

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use bmcbl_plugin_api::native::abi::{self, NativeModuleApi};
use bmcbl_plugin_runtime::PluginError;

use crate::plugins::paths::{self, PathKind, PluginRoot, ReparsePolicy};

const MAX_MODULE_BYTES: u64 = paths::MAX_NATIVE_MODULE_BYTES;
const MAX_DOWNLOAD_TEXT: usize = 256 * 1024;
static LOADED: Mutex<BTreeMap<String, usize>> = Mutex::new(BTreeMap::new());

pub(super) struct Module {
    library: Option<libloading::Library>,
    plugin: Option<String>,
    pub(super) api: NativeModuleApi,
}

impl Module {
    pub(super) fn load(plugin_root: &PluginRoot, sha256: &str) -> Result<Self, PluginError> {
        validate_digest(sha256)?;
        ensure_live(plugin_root)?;
        let plugin = plugin_root.plugin_id();
        let mut loaded = LOADED.lock().unwrap_or_else(|error| error.into_inner());
        let approval = plugin_root
            .native_approval(sha256)
            .map_err(path_error)?;
        if !approval.is_file() {
            return Err(PluginError::denied(
                "native component must be approved by the user",
            ));
        }
        let path = installed_path(plugin_root, sha256)?;
        verify_digest(&path, sha256)?;
        // SAFETY: this platform binary was installed and approved by its exact digest.
        // It executes with the BMCBL process's authority. Only its fixed ABI is resolved.
        let mut module = unsafe { Self::resolve(&path) }?;
        module.plugin = Some(plugin.to_owned());
        *loaded.entry(plugin.to_owned()).or_default() += 1;
        Ok(module)
    }

    unsafe fn resolve(path: &Path) -> Result<Self, PluginError> {
        #[cfg(windows)]
        {
            use crate::utils::windows_pe;
            let image = windows_pe::inspect_path(path)
                .map_err(|error| PluginError::invalid_input(format!("invalid native PE library: {error}")))?;
            if !image.dll || image.hybrid || image.machine != windows_pe::process_machine() {
                return Err(PluginError::invalid_input(
                    "native DLL architecture must match the launcher process; hybrid ARM64EC/ARM64X modules are not verified",
                ));
            }
        }
        // SAFETY: the caller validated and approved this specific absolute module path.
        let library =
            unsafe { open_library(path) }.map_err(|error| PluginError::app(error.to_string()))?;
        // SAFETY: the approved library promises this signature for its fixed symbol.
        let entry = unsafe { library.get::<abi::Entry>(abi::ENTRY) }
            .map_err(|error| PluginError::app(error.to_string()))?;
        // SAFETY: approved native code returns a static, readable header or null.
        let header = unsafe { entry() };
        if header.is_null() || !header.is_aligned() {
            return Err(PluginError::app(
                "native ABI header is missing or misaligned",
            ));
        }
        // SAFETY: header pointer is non-null and aligned; we initially read only the fixed prefix.
        let metadata = unsafe { *header };
        validate_header(metadata)?;
        let table = header.cast::<NativeModuleApi>();
        if !table.is_aligned() {
            return Err(PluginError::app("native ABI table is misaligned"));
        }
        // SAFETY: the validated size covers the current table prefix.
        let api = unsafe { *table };
        if api.create_instance.is_none()
            || api.submit_command.is_none()
            || api.read_events.is_none()
            || api.cancel_command.is_none()
            || api.destroy_instance.is_none()
        {
            return Err(PluginError::app(
                "native ABI table is missing a required operation",
            ));
        }
        Ok(Self {
            library: Some(library),
            plugin: None,
            api,
        })
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        drop(self.library.take());
        let Some(plugin) = self.plugin.take() else {
            return;
        };
        let mut loaded = LOADED.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(count) = loaded.get_mut(&plugin) {
            *count -= 1;
            if *count == 0 {
                loaded.remove(&plugin);
                drop(loaded);
                crate::plugins::cleanup::on_native_released(&plugin);
            }
        }
    }
}

fn validate_header(header: abi::AbiHeader) -> Result<(), PluginError> {
    if header.abi_major != abi::MAJOR
        || header.abi_minor < abi::MINOR
        || header.struct_size < NativeModuleApi::HEADER.struct_size
        || header.reserved != 0
    {
        return Err(PluginError::app(format!(
            "incompatible native ABI {}.{} (table size {})",
            header.abi_major, header.abi_minor, header.struct_size
        )));
    }
    Ok(())
}

fn verify_digest(path: &Path, expected: &str) -> Result<(), PluginError> {
    if digest_file(path)? != expected {
        return Err(PluginError::denied(
            "native component SHA-256 does not match approval",
        ));
    }
    Ok(())
}

fn digest_file(path: &Path) -> Result<String, PluginError> {
    paths::sha256_file(path, MAX_MODULE_BYTES).map_err(|error| PluginError::app(error.to_string()))
}

fn io_error(error: std::io::Error) -> PluginError {
    PluginError::app(error.to_string())
}

fn path_error(error: anyhow::Error) -> PluginError {
    PluginError::app(error.to_string())
}

fn validate_digest(value: &str) -> Result<(), PluginError> {
    paths::validate_digest(value)
        .map_err(|_| PluginError::invalid_input("expected a lowercase SHA-256 digest"))
}

fn installed_path(plugin_root: &PluginRoot, sha: &str) -> Result<PathBuf, PluginError> {
    let relative = Path::new(paths::NATIVE_DIR)
        .join(sha)
        .join(paths::native_library_name());
    plugin_root
        .resolve_existing(relative, PathKind::File, ReparsePolicy::Reject)
        .map_err(|error| PluginError::denied(format!("invalid native component path: {error}")))
}

pub(super) fn stage_download(
    plugin_root: &PluginRoot,
    path: &Path,
    sha: &str,
) -> Result<(), PluginError> {
    validate_digest(sha)?;
    ensure_live(plugin_root)?;
    let path = download_path(path)?;
    install_file(plugin_root, &path, sha)
}

fn download_path(path: &Path) -> Result<PathBuf, PluginError> {
    let downloads = crate::utils::file_ops::mod_downloads_dir()
        .canonicalize()
        .map_err(io_error)?;
    let path = path.canonicalize().map_err(io_error)?;
    if !path.starts_with(downloads) || !path.is_file() {
        return Err(PluginError::denied(
            "native component must come from the download cache",
        ));
    }
    Ok(path)
}

pub(super) fn read_download_text(path: &Path) -> Result<String, PluginError> {
    let mut bytes = Vec::new();
    File::open(download_path(path)?)
        .map_err(io_error)?
        .take(MAX_DOWNLOAD_TEXT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    if bytes.len() > MAX_DOWNLOAD_TEXT {
        return Err(PluginError::invalid_input("download text exceeds 256 KiB"));
    }
    String::from_utf8(bytes).map_err(|error| PluginError::invalid_input(error.to_string()))
}

pub(super) fn verify_installed(plugin_root: &PluginRoot, sha: &str) -> Result<(), PluginError> {
    validate_digest(sha)?;
    ensure_live(plugin_root)?;
    verify_digest(&installed_path(plugin_root, sha)?, sha)
}

pub(super) fn approve_staged(plugin_root: &PluginRoot, sha: &str) -> Result<(), PluginError> {
    verify_installed(plugin_root, sha)?;
    write_approval(plugin_root, sha)
}

pub(super) fn approve_installed(plugin_root: &PluginRoot, sha: &str) -> Result<(), PluginError> {
    approve_staged(plugin_root, sha)
}

fn ensure_live(plugin_root: &PluginRoot) -> Result<(), PluginError> {
    if !plugin_root.manifest_path().is_file()
        || plugin_root.root().parent().is_some_and(|plugins_dir| {
            crate::plugins::state::is_pending_remove(plugins_dir, plugin_root.plugin_id())
        })
    {
        return Err(PluginError::denied(
            "native component was removed with its plugin",
        ));
    }
    Ok(())
}

fn install_file(plugin_root: &PluginRoot, path: &Path, sha: &str) -> Result<(), PluginError> {
    let destination = plugin_root
        .ensure_dir(Path::new(paths::NATIVE_DIR).join(sha))
        .map_err(|error| PluginError::app(error.to_string()))?;
    let target = destination.join(paths::native_library_name());
    if target.exists() {
        return verify_digest(&target, sha);
    }
    let mut staged = tempfile::NamedTempFile::new_in(&destination).map_err(io_error)?;
    let mut input = File::open(path)
        .map_err(io_error)?
        .take(MAX_MODULE_BYTES + 1);
    std::io::copy(&mut input, &mut staged).map_err(io_error)?;
    verify_digest(staged.path(), sha)?;
    staged.as_file().sync_all().map_err(io_error)?;
    match staged.persist_noclobber(&target) {
        Ok(_) => Ok(()),
        Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
            verify_digest(&target, sha)
        }
        Err(error) => Err(io_error(error.error)),
    }
}

pub(super) fn approve_file(plugin_root: &PluginRoot, path: &Path) -> Result<String, PluginError> {
    ensure_live(plugin_root)?;
    let extension = std::env::consts::DLL_EXTENSION;
    if !path.is_file()
        || !path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case(extension))
    {
        return Err(PluginError::invalid_input(
            "choose a native library for this platform",
        ));
    }
    let sha = digest_file(path)?;
    install_file(plugin_root, path, &sha)?;
    write_approval(plugin_root, &sha)?;
    Ok(sha)
}

fn write_approval(plugin_root: &PluginRoot, sha: &str) -> Result<(), PluginError> {
    let approvals = plugin_root
        .ensure_dir(
            Path::new(paths::DATA_DIR)
                .join(paths::APPROVALS_DIR)
                .join(paths::NATIVE_APPROVALS_DIR),
        )
        .map_err(|error| PluginError::app(error.to_string()))?;
    fs::write(approvals.join(sha), []).map_err(io_error)
}

unsafe fn open_library(path: &Path) -> Result<libloading::Library, libloading::Error> {
    #[cfg(windows)]
    {
        use libloading::os::windows::{
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, Library,
        };
        // SAFETY: the caller validated the binary. Resolve dependencies from the module and System32.
        unsafe {
            Library::load_with_flags(
                path,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        }
        .map(Into::into)
    }
    #[cfg(not(windows))]
    {
        // SAFETY: the caller validated the approved absolute module path.
        unsafe { libloading::Library::new(path) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_incompatible_or_short_tables() {
        let valid = NativeModuleApi::HEADER;
        assert!(validate_header(valid).is_ok());
        assert!(
            validate_header(abi::AbiHeader {
                abi_major: valid.abi_major + 1,
                ..valid
            })
            .is_err()
        );
        assert!(
            validate_header(abi::AbiHeader {
                struct_size: valid.struct_size - 1,
                ..valid
            })
            .is_err()
        );
    }
}
