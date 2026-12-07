use std::path::{Path, PathBuf};

use anyhow::Result;
use futures::channel::oneshot;

use crate::PathPromptOptions;

use super::App;

impl App {
    /// Return the full path of the current application bundle.
    pub fn app_path(&self) -> Result<PathBuf> {
        self.platform.app_path()
    }

    /// Return the path of an auxiliary executable in the application bundle.
    pub fn path_for_auxiliary_executable(&self, name: &str) -> Result<PathBuf> {
        self.platform.path_for_auxiliary_executable(name)
    }

    /// Prompt the user to select existing paths.
    pub fn prompt_for_paths(
        &self,
        options: PathPromptOptions,
    ) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
        self.platform.prompt_for_paths(options)
    }

    /// Prompt for readable files and pass allowed extensions to the native picker,
    /// when supported. Extensions omit the leading dot.
    pub fn prompt_for_files(
        &self,
        options: PathPromptOptions,
        extensions: &[&str],
    ) -> oneshot::Receiver<Result<Option<Vec<PathBuf>>>> {
        self.platform.prompt_for_files(options, extensions)
    }

    /// Export a completed file to a document provider; returns its display name
    /// or None on cancellation, never a filesystem path.
    pub fn export_document(
        &self,
        source: &Path,
        suggested_name: &str,
        mime: &str,
    ) -> oneshot::Receiver<Result<Option<String>>> {
        self.platform.export_document(source, suggested_name, mime)
    }

    /// Prompt the user to select a new file path.
    pub fn prompt_new_path(
        &self,
        directory: &Path,
        suggested_name: Option<&str>,
    ) -> oneshot::Receiver<Result<Option<PathBuf>>> {
        self.platform.prompt_new_path(directory, suggested_name)
    }

    /// Open an application installed by the operating system.
    pub fn open_installed_application(&self, application_id: &str) -> Result<()> {
        self.platform.open_installed_application(application_id)
    }

    /// Reveal a path in the platform file manager.
    pub fn reveal_path(&self, path: &Path) {
        self.platform.reveal_path(path);
    }

    /// Open a path with the system default application.
    pub fn open_with_system(&self, path: &Path) {
        self.platform.open_with_system(path);
    }

    /// Return whether the file picker can mix files and directories.
    pub fn can_select_mixed_paths(&self) -> bool {
        self.platform.can_select_mixed_paths()
    }
}
