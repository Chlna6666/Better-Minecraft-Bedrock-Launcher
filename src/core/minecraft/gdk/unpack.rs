use crate::core::minecraft::gdk::stream::MsiXVDStream;
use crate::core::minecraft::paths::GameDataLocation;
use crate::tasks::TaskStage;
use crate::tasks::runtime::blocking;
use crate::tasks::runtime::spawn_archive_task;
use crate::tasks::task_manager::{
    ProgressUpdate, TaskFinishStatus, TaskOptions, TaskType, create_task, finish_task,
    is_cancelled, update_progress,
};
use std::path::PathBuf;
use tracing::{error, info};

pub(crate) fn start_unpack_gdk_task(
    input_path: impl Into<PathBuf>,
    version_dir: PathBuf,
    data_location: GameDataLocation,
) -> Result<String, String> {
    let task_id = create_task(
        TaskOptions::new(
            t!("TaskTitle.install_gdk_game").to_string(),
            TaskStage::INITIALIZING,
        )
        .detail(
            version_dir
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
        )
        .kind(TaskType::Stage)
        .in_current_scope(),
    )?;

    let input_path_buf = input_path.into();
    info!(
        target: "bmcbl::operation",
        task_id = %task_id,
        operation = "GDK 安装",
        "已创建 GDK 本地安装任务"
    );

    spawn_archive_task(task_id.clone(), {
        let task_id = task_id.clone();
        async move {
            let task_id_for_error = task_id.clone();
            if let Err(error) = blocking::run_archive(move || {
                run_unpack_gdk_task(task_id, input_path_buf, version_dir, data_location);
            })
            .await
            {
                finish_task(
                    &task_id_for_error,
                    TaskFinishStatus::Error,
                    Some(format!("GDK 解包工作线程异常结束: {error}")),
                );
            }
        }
    })?;

    Ok(task_id)
}

fn run_unpack_gdk_task(
    task_id: String,
    input_path: PathBuf,
    version_dir: PathBuf,
    data_location: GameDataLocation,
) {
    #[cfg(not(any(windows, target_os = "linux")))]
    let _ = data_location;
    update_progress(
        &task_id,
        ProgressUpdate::advance(0).stage(TaskStage::INITIALIZING),
    );

    if is_cancelled(&task_id) {
        finish_task(
            &task_id,
            TaskFinishStatus::Cancelled,
            Some("cancelled before start".into()),
        );
        return;
    }

    let mut stream = match MsiXVDStream::new(&input_path) {
        Ok(stream) => stream,
        Err(error) => {
            let message = format!("GDK file parse error: {error}");
            error!("{message}");
            finish_task(&task_id, TaskFinishStatus::Error, Some(message));
            return;
        }
    };

    update_progress(
        &task_id,
        ProgressUpdate::advance(0).stage(TaskStage::EXTRACTING),
    );

    match stream.extract_to(&version_dir, task_id.clone()) {
        Ok(()) => {
            #[cfg(any(windows, target_os = "linux"))]
            if let Err(error) = crate::core::version::settings::initialize_gdk_data_location(
                &version_dir,
                data_location,
            ) {
                finish_task(&task_id, TaskFinishStatus::Error, Some(error));
                return;
            }
            info!(
                target: "bmcbl::operation",
                task_id = %task_id,
                operation = "GDK 安装",
                "GDK 解包完成"
            );
            finish_task(
                &task_id,
                TaskFinishStatus::Completed,
                Some(format!("已安装到 {}", version_dir.display())),
            );
            crate::core::version::catalog_events::notify_local_versions_changed([
                version_dir.clone()
            ]);
        }
        Err(error) if error == "cancelled" || is_cancelled(&task_id) => {
            if let Err(cleanup_error) = std::fs::remove_dir_all(&version_dir) {
                error!(
                    path = %version_dir.display(),
                    ?cleanup_error,
                    "failed to remove cancelled GDK install directory"
                );
            }
            finish_task(
                &task_id,
                TaskFinishStatus::Cancelled,
                Some("user cancelled".into()),
            );
        }
        Err(error) => {
            let message = format!("extract failed: {error}");
            error!("{message}");
            finish_task(&task_id, TaskFinishStatus::Error, Some(message));
        }
    }
}
