use super::LaunchTask;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::oneshot;

#[tokio::test]
async fn launch_reports_pid_before_waiting_for_final_statistics() -> Result<(), String> {
    let (completion_tx, completion) = oneshot::channel();
    let (monitor_tx, session_monitor) = oneshot::channel();
    let (exit_tx, exit_rx) = oneshot::channel::<()>();
    let saved = Arc::new(AtomicBool::new(false));
    let saved_by_monitor = Arc::clone(&saved);
    let monitor = tokio::spawn(async move {
        let _ = exit_rx.await;
        saved_by_monitor.store(true, Ordering::SeqCst);
    });
    assert!(monitor_tx.send(Some(monitor)).is_ok());
    assert!(completion_tx.send(Ok(Some(42))).is_ok());
    let mut launch = LaunchTask {
        task_id: "test-launch".to_string(),
        completion,
        session_monitor,
        spawn_error: None,
    };

    assert_eq!(launch.wait().await?, Some(42));
    let finished = launch.wait_for_session();
    tokio::pin!(finished);
    assert!(futures::poll!(&mut finished).is_pending());
    assert!(!saved.load(Ordering::SeqCst));
    assert!(exit_tx.send(()).is_ok());
    finished.await?;
    assert!(saved.load(Ordering::SeqCst));
    Ok(())
}

#[tokio::test]
async fn launch_without_session_monitor_finishes_immediately() -> Result<(), String> {
    let (completion_tx, completion) = oneshot::channel();
    let (monitor_tx, session_monitor) = oneshot::channel();
    assert!(completion_tx.send(Ok(None)).is_ok());
    assert!(monitor_tx.send(None).is_ok());
    let mut launch = LaunchTask {
        task_id: "test-launch".to_string(),
        completion,
        session_monitor,
        spawn_error: None,
    };

    assert_eq!(launch.wait().await?, None);
    launch.wait_for_session().await
}

#[test]
fn deleted_default_skin_is_not_deployed_or_recreated_on_repeated_launch_preparation()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::core::version::settings::{
        FileRedirectionConfig, VANILLA_SKIN_PACK_REDIRECTION_SOURCE, VersionConfig,
    };
    use serde_json::{Value, json};
    use std::fs;
    let tmp = tempfile::tempdir()?;
    let pack = tmp.path().join("skinpack (56)");
    // A legacy config may carry only the runtime rule, not the explicit selection.
    let mut settings: VersionConfig = serde_json::from_value(json!({"file_redirections":[
        {"source": tmp.path().join(VANILLA_SKIN_PACK_REDIRECTION_SOURCE), "target": pack, "kind":"directory"}
    ]}))?;
    settings.normalize_managed_redirections();
    settings.file_redirections.push(FileRedirectionConfig {
        source: "unrelated".into(),
        target: "not-yet-created".into(),
        kind: Some("directory".into()),
    });
    for state in [
        "deleted",
        "empty-folder",
        "blank",
        "broken",
        "restored",
        "deleted-again",
    ] {
        let manifest = pack.join("manifest.json");
        match state {
            "deleted" => (),
            "empty-folder" => fs::create_dir(&pack)?,
            "blank" => fs::write(&manifest, " ")?,
            "broken" => fs::write(&manifest, "{")?,
            "restored" => fs::write(&manifest, r#"{"format_version":1}"#)?,
            _ => {
                fs::remove_file(manifest)?;
                fs::remove_dir(&pack)?;
            }
        }
        let rules = settings.effective_file_redirections(tmp.path());
        let out =
            super::write_bloader_config(tmp.path(), &settings, None, json!(rules), json!([]))?;
        let runtime: Value = serde_json::from_slice(&fs::read(out)?)?;
        let rules = runtime["file_redirections"].as_array().unwrap();
        assert_eq!(rules.len(), if state == "restored" { 2 } else { 1 });
        assert!(rules.iter().any(|rule| rule["target"] == "not-yet-created"));
        if state.starts_with("deleted") {
            assert!(!pack.exists());
        }
        settings = serde_json::from_value(runtime)?;
        settings.normalize_managed_redirections();
        assert_eq!(
            settings.vanilla_skin_pack_redirect.as_deref(),
            pack.to_str()
        );
    }
    Ok(())
}
#[test]
fn uwp_native_arm_or_legacy_never_uses_embedded_x64_loader() {
    use super::{effective_loader, PackageArchitecture};
    use crate::core::version::settings::LoaderMode;
    for package in [
        PackageArchitecture::Arm32,
        PackageArchitecture::Arm64,
        PackageArchitecture::Unknown,
        PackageArchitecture::X86,
    ] {
        assert_eq!(effective_loader(false, false, package, LoaderMode::BLoader), LoaderMode::Vanilla);
    }
    assert_eq!(effective_loader(false, false, PackageArchitecture::X64, LoaderMode::Vanilla), LoaderMode::BLoader);
    assert_eq!(effective_loader(false, true, PackageArchitecture::X64, LoaderMode::BLoader), LoaderMode::Vanilla);
    assert_eq!(effective_loader(true, false, PackageArchitecture::Arm64, LoaderMode::Vanilla), LoaderMode::Vanilla);
    // Explicit GDK requests are retained for validation rather than silently
    // changing a user's configured loader/data behavior.
    assert_eq!(effective_loader(true, false, PackageArchitecture::Arm64, LoaderMode::BLoader), LoaderMode::BLoader);
}

#[test]
fn native_game_isa_selects_bloader_and_levilamina_stays_x64_only() {
    use super::{loader_matches_architecture, PackageArchitecture};
    use crate::core::version::settings::LoaderMode;
    assert!(loader_matches_architecture(LoaderMode::BLoader, PackageArchitecture::X64));
    assert!(loader_matches_architecture(LoaderMode::BLoader, PackageArchitecture::Arm64));
    assert!(!loader_matches_architecture(LoaderMode::PreLoader, PackageArchitecture::Arm64));
    assert!(!loader_matches_architecture(LoaderMode::BLoader, PackageArchitecture::Arm32));
    assert!(!loader_matches_architecture(LoaderMode::BLoader, PackageArchitecture::Unknown));
}
