use gpui::Window;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tracing::warn;

const FILE_DIALOG_DEBOUNCE: Duration = Duration::from_millis(350);

static NATIVE_FILE_DIALOG_GATE: LazyLock<Mutex<NativeFileDialogGate>> =
    LazyLock::new(|| Mutex::new(NativeFileDialogGate::default()));

#[derive(Default)]
struct NativeFileDialogGate {
    open: bool,
    last_closed_at: Option<Instant>,
}

impl NativeFileDialogGate {
    fn try_open(&mut self, now: Instant) -> bool {
        if self.open
            || self.last_closed_at.is_some_and(|last_closed_at| {
                now.saturating_duration_since(last_closed_at) < FILE_DIALOG_DEBOUNCE
            })
        {
            return false;
        }

        self.open = true;
        true
    }

    fn close(&mut self, now: Instant) {
        self.open = false;
        self.last_closed_at = Some(now);
    }
}

struct NativeFileDialogGuard;

impl Drop for NativeFileDialogGuard {
    fn drop(&mut self) {
        native_file_dialog_gate().close(Instant::now());
    }
}

fn native_file_dialog_gate() -> MutexGuard<'static, NativeFileDialogGate> {
    match NATIVE_FILE_DIALOG_GATE.lock() {
        Ok(gate) => gate,
        Err(poisoned_gate) => {
            warn!("recovering poisoned native file dialog gate");
            poisoned_gate.into_inner()
        }
    }
}

fn try_open_native_file_dialog() -> Option<NativeFileDialogGuard> {
    native_file_dialog_gate()
        .try_open(Instant::now())
        .then_some(NativeFileDialogGuard)
}

/// Requests local, readable files without blocking the platform event loop.
pub fn prompt_for_files(
    window: Option<&Window>,
    filter_name: &str,
    extensions: &[&str],
    multiple: bool,
    cx: &gpui::App,
) -> Option<impl Future<Output = anyhow::Result<Vec<PathBuf>>> + use<>> {
    let guard = try_open_native_file_dialog()?;
    #[cfg(not(target_os = "android"))]
    let selection = {
        let _ = cx;
        let mut dialog = rfd::AsyncFileDialog::new();
        if let Some(window) = window {
            window.activate_window();
            dialog = dialog.set_parent(window);
        }
        if !extensions.is_empty() {
            dialog = dialog.add_filter(filter_name, extensions);
        }
        async move {
            Ok::<Vec<PathBuf>, anyhow::Error>(if multiple {
                dialog
                    .pick_files()
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .map(|file| file.path().to_owned())
                    .collect()
            } else {
                dialog
                    .pick_file()
                    .await
                    .into_iter()
                    .map(|file| file.path().to_owned())
                    .collect()
            })
        }
    };
    #[cfg(target_os = "android")]
    let selection = {
        let _ = window;
        let documents = cx.prompt_for_files(
            gpui::PathPromptOptions {
                files: true,
                directories: false,
                multiple,
                prompt: Some(filter_name.to_owned().into()),
            },
            extensions,
        );
        async move { Ok::<Vec<PathBuf>, anyhow::Error>(documents.await??.unwrap_or_default()) }
    };
    let extensions = extensions
        .iter()
        .map(|extension| extension.to_string())
        .collect::<Vec<_>>();
    Some(async move {
        let _guard = guard;
        validate_selection(selection.await?, &extensions)
    })
}

fn validate_selection(files: Vec<PathBuf>, extensions: &[String]) -> anyhow::Result<Vec<PathBuf>> {
    if !extensions.is_empty()
        && files.iter().any(|path| {
            !path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|actual| {
                    extensions
                        .iter()
                        .any(|allowed| actual.eq_ignore_ascii_case(allowed))
                })
        })
    {
        anyhow::bail!(
            "{}",
            t!("FilePicker.unsupported", extensions = extensions.join(", "))
        );
    }
    Ok(files)
}

pub fn prompt_for_file(
    window: Option<&Window>,
    filter_name: &str,
    extensions: &[&str],
    cx: &gpui::App,
) -> Option<impl Future<Output = anyhow::Result<Option<PathBuf>>> + use<>> {
    let selection = prompt_for_files(window, filter_name, extensions, false, cx)?;
    Some(async move { Ok(selection.await?.into_iter().next()) })
}

pub fn report_failure(cx: &mut gpui::App, error: anyhow::Error) {
    warn!(%error, "file picker failed");
    crate::ui::components::toast::error(cx, t!("FilePicker.failed", error = error.to_string()));
}

pub fn with_file<T: 'static>(
    filter_name: &str,
    extensions: &[&str],
    cx: &mut gpui::Context<T>,
    apply: impl FnOnce(&mut T, Option<PathBuf>, &mut gpui::Context<T>) + 'static,
) {
    let Some(selection) = prompt_for_file(None, filter_name, extensions, cx) else {
        return;
    };
    cx.spawn(async move |view, cx| {
        let result = selection.await;
        let _ = view.update(cx, |view, cx| match result {
            Ok(path) => apply(view, path, cx),
            Err(error) => report_failure(cx, error),
        });
    })
    .detach();
}

pub fn pick_directory_path(window: &Window, cx: &mut gpui::App) -> Option<String> {
    #[cfg(not(target_os = "android"))]
    {
        let _ = cx;
        let _dialog_guard = try_open_native_file_dialog()?;
        window.activate_window();
        rfd::FileDialog::new()
            .set_parent(window)
            .pick_folder()
            .map(|path| path.to_string_lossy().into_owned())
    }
    #[cfg(target_os = "android")]
    {
        let _ = window;
        crate::ui::components::toast::error(cx, t!("FilePicker.android_directory_unavailable"));
        None
    }
}

pub fn pick_save_path(
    filter_name: &str,
    extensions: &[&str],
    default_file_name: &str,
    cx: &mut gpui::App,
) -> Option<String> {
    #[cfg(not(target_os = "android"))]
    {
        let _ = cx;
        pick_desktop_save_path(filter_name, extensions, default_file_name)
    }
    #[cfg(target_os = "android")]
    {
        let _ = (filter_name, extensions, default_file_name);
        crate::ui::components::toast::error(cx, t!("FilePicker.android_export_unavailable"));
        None
    }
}

#[cfg(not(target_os = "android"))]
pub fn pick_desktop_save_path(
    filter_name: &str,
    extensions: &[&str],
    default_file_name: &str,
) -> Option<String> {
    let _guard = try_open_native_file_dialog()?;
    let mut dialog = rfd::FileDialog::new().set_file_name(default_file_name);
    if !extensions.is_empty() {
        dialog = dialog.add_filter(filter_name, extensions);
    }
    dialog
        .save_file()
        .map(|path| path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::{NativeFileDialogGate, validate_selection};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    #[test]
    fn extension_validation_rejects_a_mixed_batch_and_accepts_uppercase() {
        let allowed = ["mcpack".to_owned(), "zip".to_owned()];
        let valid = PathBuf::from("example.MCPACK");
        assert_eq!(
            validate_selection(vec![valid.clone()], &allowed).unwrap(),
            vec![valid.clone()]
        );
        assert!(
            validate_selection(vec![valid, PathBuf::from("example.mcpack.exe")], &allowed).is_err()
        );
        assert!(validate_selection(Vec::new(), &allowed).unwrap().is_empty());
    }

    #[test]
    fn native_file_dialog_gate_rejects_duplicate_and_recent_requests() {
        let mut gate = NativeFileDialogGate::default();
        let opened_at = Instant::now();

        assert!(gate.try_open(opened_at));
        assert!(!gate.try_open(opened_at));

        gate.close(opened_at);
        assert!(!gate.try_open(opened_at + Duration::from_millis(349)));
        assert!(gate.try_open(opened_at + Duration::from_millis(350)));
    }
}
