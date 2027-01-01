use crate::tasks::TaskStage;
use std::future::Future;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::{Duration, Instant};

use once_cell::sync::OnceCell;
use rayon::{ThreadPool, ThreadPoolBuilder};
use tokio::runtime::{Handle, Runtime};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, oneshot};
use tokio::task::{AbortHandle, JoinHandle};
use tracing::{debug, error, warn};

use super::scheduler::{self, TaskPool};
use super::task_manager::{
    ProgressUpdate, TaskFinishStatus, TaskOptions, TaskVisibility, create_task, finish_task,
    is_cancelled, mark_task_queued, mark_task_running, refresh_task_telemetry, register_abort_handle,
    register_cooperative_cancel, remove_task, snapshot_arc, task_priority, update_progress,
};

const DEFAULT_BLOCKING_TIMEOUT: Duration = Duration::from_secs(30);
const FALLBACK_LOGICAL_THREADS: usize = 2;

static APP_RUNTIME: OnceCell<AppRuntime> = OnceCell::new();

pub struct AppRuntime {
    io: Runtime,
    /// download / archive 运行时按需惰性创建，避免启动时就构建 3 个多线程运行时。
    /// 没有显式 shutdown 路径：运行时随进程存活，未初始化的 OnceCell 在进程退出时无需清理。
    download: OnceCell<Runtime>,
    archive: OnceCell<Runtime>,
    cpu: OnceCell<ThreadPool>,
    blocking_slots: Arc<Semaphore>,
}

fn logical_thread_count() -> usize {
    std::thread::available_parallelism()
        .map(NonZeroUsize::get)
        .unwrap_or(FALLBACK_LOGICAL_THREADS)
}

fn build_download_runtime() -> std::io::Result<Runtime> {
    let logical_threads = logical_thread_count();
    let download_workers = logical_threads.saturating_sub(1).clamp(2, 6);
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(download_workers)
        .max_blocking_threads(logical_threads.saturating_add(2).clamp(4, 8))
        .thread_name("bmcbl-download")
        .on_thread_park(crate::utils::memory::runtime_thread_idle)
        .build()
}

fn build_cpu_pool() -> Result<ThreadPool, rayon::ThreadPoolBuildError> {
    ThreadPoolBuilder::new()
        .num_threads(logical_thread_count().max(1))
        .thread_name(|index| format!("bmcbl-cpu-{index}"))
        .build()
}

fn build_archive_runtime() -> std::io::Result<Runtime> {
    let logical_threads = logical_thread_count();
    let archive_workers = logical_threads.saturating_sub(1).clamp(2, 4);
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(archive_workers)
        .max_blocking_threads(logical_threads.saturating_add(1).clamp(4, 6))
        .thread_name("bmcbl-archive")
        .on_thread_park(crate::utils::memory::runtime_thread_idle)
        .build()
}

impl AppRuntime {
    fn build() -> anyhow::Result<Self> {
        let logical_threads = logical_thread_count();
        let background_threads = background_thread_limit(logical_threads);
        // io runtime 的 worker 数不再按逻辑核 x2 超订；阻塞线程上限保持 x2。
        let io_workers = logical_threads.max(4);

        let io = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(io_workers)
            .max_blocking_threads(background_threads)
            .thread_stack_size(1024 * 1024)
            .thread_name("bmcbl-io")
            .on_thread_park(crate::utils::memory::runtime_thread_idle)
            .build()?;

        Ok(Self {
            io,
            download: OnceCell::new(),
            archive: OnceCell::new(),
            cpu: OnceCell::new(),
            blocking_slots: Arc::new(Semaphore::new(background_threads)),
        })
    }

    fn cpu_pool(&self) -> Result<&ThreadPool, String> {
        self.cpu
            .get_or_try_init(build_cpu_pool)
            .map_err(|error| format!("初始化 CPU 运行时失败: {error}"))
    }

    async fn cpu_pool_async(&'static self) -> Result<&'static ThreadPool, String> {
        if let Some(pool) = self.cpu.get() {
            return Ok(pool);
        }
        self.io
            .spawn_blocking(move || self.cpu_pool())
            .await
            .map_err(|error| format!("CPU 运行时初始化异常结束: {error}"))?
    }

    fn download_runtime(&self) -> Result<&Runtime, String> {
        self.download
            .get_or_try_init(build_download_runtime)
            .map_err(|error| format!("初始化下载运行时失败: {error}"))
    }

    fn archive_runtime(&self) -> Result<&Runtime, String> {
        self.archive
            .get_or_try_init(build_archive_runtime)
            .map_err(|error| format!("初始化安装运行时失败: {error}"))
    }

    pub fn io_handle(&self) -> &Handle {
        self.io.handle()
    }

    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        let _ui_io = crate::utils::ui_thread::blocking_scope("tasks::block_on");
        self.io.block_on(future)
    }

    pub fn spawn_io<F>(&self, future: F) -> JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.io.spawn(future)
    }

    fn spawn_download<F>(&self, future: F) -> Result<JoinHandle<F::Output>, String>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        Ok(self.download_runtime()?.spawn(future))
    }

    fn spawn_download_blocking<T, F>(&self, operation: F) -> Result<JoinHandle<T>, String>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        Ok(self.download_runtime()?.spawn_blocking(operation))
    }

    fn spawn_archive<F>(&self, future: F) -> Result<JoinHandle<F::Output>, String>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        Ok(self.archive_runtime()?.spawn(future))
    }

    fn spawn_io_blocking<T, F>(&self, operation: F) -> JoinHandle<T>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        self.io.spawn_blocking(operation)
    }

    fn spawn_archive_blocking<T, F>(&self, operation: F) -> Result<JoinHandle<T>, String>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        Ok(self.archive_runtime()?.spawn_blocking(operation))
    }

    async fn spawn_cpu<T, F>(&'static self, operation: F) -> Result<oneshot::Receiver<T>, String>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let (sender, receiver) = oneshot::channel();
        self.cpu_pool_async().await?.spawn(move || {
            if sender.send(operation()).is_err() {
                debug!("CPU task result receiver was released");
            }
        });
        Ok(receiver)
    }
}

pub fn initialize_app_runtime() -> anyhow::Result<&'static AppRuntime> {
    APP_RUNTIME.get_or_try_init(AppRuntime::build)
}

pub fn app_runtime() -> Result<&'static AppRuntime, String> {
    APP_RUNTIME
        .get()
        .ok_or_else(|| "应用运行时尚未初始化".to_string())
}

pub fn io_handle() -> Result<Handle, String> {
    Ok(app_runtime()?.io_handle().clone())
}

pub fn spawn_io<F>(future: F) -> Result<JoinHandle<F::Output>, String>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    Ok(app_runtime()?.spawn_io(future))
}

/// Returns the process-owned concurrency budget for independent archive inspections.
pub(crate) fn archive_inspection_parallelism() -> usize {
    logical_thread_count().saturating_sub(1).clamp(2, 6)
}

pub async fn run_cpu<T, F>(operation: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    app_runtime()?
        .spawn_cpu(operation)
        .await?
        .await
        .map_err(|error| format!("CPU 任务异常结束: {error}"))
}

pub fn install_cpu<T, F>(operation: F) -> Result<T, String>
where
    T: Send,
    F: FnOnce() -> T + Send,
{
    Ok(app_runtime()?.cpu_pool()?.install(operation))
}

pub fn spawn_download_task<F>(task_id: String, future: F) -> Result<AbortHandle, String>
where
    F: Future<Output = ()> + Send + 'static,
{
    register_cooperative_cancel(task_id.clone());
    let runtime = app_runtime()?;
    let priority = task_priority(&task_id).unwrap_or_default();
    let task_id_for_worker = task_id.clone();
    let join_handle = runtime.spawn_download(async move {
        update_progress(
            &task_id_for_worker,
            ProgressUpdate::advance(0).stage(TaskStage::QUEUED),
        );
        mark_task_queued(&task_id_for_worker);
        let Some(_slot) =
            scheduler::acquire(TaskPool::Download, &task_id_for_worker, priority).await
        else {
            if !is_cancelled(&task_id_for_worker) {
                finish_task(
                    &task_id_for_worker,
                    TaskFinishStatus::Error,
                    Some("下载队列已关闭".to_string()),
                );
            }
            return;
        };

        if is_cancelled(&task_id_for_worker) {
            finish_task(
                &task_id_for_worker,
                TaskFinishStatus::Cancelled,
                Some("cancelled before start".to_string()),
            );
            return;
        }
        mark_task_running(&task_id_for_worker);

        let telemetry_task_id = task_id_for_worker.clone();
        let telemetry_watchdog = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(250));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval.tick().await;
            loop {
                interval.tick().await;
                if !refresh_task_telemetry(&telemetry_task_id) {
                    break;
                }
            }
        });

        future.await;
        telemetry_watchdog.abort();
    })?;

    let abort_handle = join_handle.abort_handle();
    let _ = runtime.spawn_download(async move {
        match join_handle.await {
            Ok(()) => {}
            Err(error) if error.is_cancelled() => {}
            Err(error) => {
                error!(task_id = %task_id, ?error, "download task failed before finishing");
                finish_task(
                    &task_id,
                    TaskFinishStatus::Error,
                    Some(format!("下载任务异常结束: {error}")),
                );
            }
        }
    });

    Ok(abort_handle)
}

pub fn spawn_archive_task<F>(task_id: String, future: F) -> Result<(), String>
where
    F: Future<Output = ()> + Send + 'static,
{
    register_cooperative_cancel(task_id.clone());
    let runtime = app_runtime()?;
    let priority = task_priority(&task_id).unwrap_or_default();
    let task_id_for_worker = task_id.clone();
    let join_handle = runtime.spawn_archive(async move {
        update_progress(
            &task_id_for_worker,
            ProgressUpdate::advance(0).stage(TaskStage::QUEUED),
        );
        mark_task_queued(&task_id_for_worker);
        let Some(_slot) =
            scheduler::acquire(TaskPool::Archive, &task_id_for_worker, priority).await
        else {
            if !is_cancelled(&task_id_for_worker) {
                finish_task(
                    &task_id_for_worker,
                    TaskFinishStatus::Error,
                    Some("安装队列已关闭".to_string()),
                );
            }
            return;
        };

        if is_cancelled(&task_id_for_worker) {
            finish_task(
                &task_id_for_worker,
                TaskFinishStatus::Cancelled,
                Some("cancelled before start".to_string()),
            );
            return;
        }
        mark_task_running(&task_id_for_worker);
        future.await;
    })?;

    let _ = runtime.spawn_archive(async move {
        match join_handle.await {
            Ok(()) => {
                let still_running =
                    snapshot_arc(&task_id).is_some_and(|snapshot| !snapshot.is_terminal());
                if still_running && !is_cancelled(&task_id) {
                    finish_task(
                        &task_id,
                        TaskFinishStatus::Error,
                        Some("安装任务未完成就退出".to_string()),
                    );
                }
            }
            Err(error) if error.is_cancelled() => {}
            Err(error) => {
                error!(task_id = %task_id, ?error, "archive task failed before finishing");
                finish_task(
                    &task_id,
                    TaskFinishStatus::Error,
                    Some(format!("安装任务异常结束: {error}")),
                );
            }
        }
    });

    Ok(())
}

fn background_thread_limit(logical_threads: usize) -> usize {
    logical_threads.max(1).saturating_mul(2)
}

fn spawn_blocking_with_permit<T, F>(
    runtime: &AppRuntime,
    permit: OwnedSemaphorePermit,
    operation: F,
) -> JoinHandle<Result<T, String>>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    runtime.spawn_io_blocking(move || {
        let outcome = operation();
        drop(permit);
        outcome
    })
}

pub struct BlockingTaskOptions {
    pub title: &'static str,
    pub detail: Option<String>,
    pub timeout: Option<Duration>,
}

impl BlockingTaskOptions {
    pub fn hidden(title: &'static str) -> Self {
        Self {
            title,
            detail: None,
            timeout: Some(DEFAULT_BLOCKING_TIMEOUT),
        }
    }
}

struct HiddenTaskGuard {
    task_id: String,
    abort_handle: AbortHandle,
    completed: bool,
}

impl HiddenTaskGuard {
    fn complete(mut self, status: TaskFinishStatus, message: Option<String>) {
        self.completed = true;
        finish_task(&self.task_id, status, message);
        remove_task(&self.task_id);
    }
}

impl Drop for HiddenTaskGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        self.abort_handle.abort();
        finish_task(
            &self.task_id,
            TaskFinishStatus::Cancelled,
            Some("调用方已取消任务".to_string()),
        );
        remove_task(&self.task_id);
    }
}

pub mod blocking {
    use super::*;

    pub fn spawn_download<T, F>(operation: F) -> Result<JoinHandle<T>, String>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        app_runtime()?.spawn_download_blocking(operation)
    }

    pub async fn run_io<T, F>(operation: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        app_runtime()?
            .spawn_io_blocking(operation)
            .await
            .map_err(|error| format!("后台阻塞任务异常结束: {error}"))
    }

    pub async fn run_archive<T, F>(operation: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        app_runtime()?
            .spawn_archive_blocking(operation)?
            .await
            .map_err(|error| format!("安装阻塞任务异常结束: {error}"))
    }

    pub async fn run<T, F>(options: BlockingTaskOptions, operation: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, String> + Send + 'static,
    {
        let runtime = app_runtime()?;
        let permit = Arc::clone(&runtime.blocking_slots)
            .acquire_owned()
            .await
            .map_err(|error| format!("后台任务队列已关闭: {error}"))?;
        let mut task_options =
            TaskOptions::new(options.title, TaskStage::RUNNING).visibility(TaskVisibility::Hidden);
        if let Some(detail) = options.detail {
            task_options = task_options.detail(detail);
        }
        let task_id = create_task(task_options)?;
        let started_at = Instant::now();
        let join_handle = spawn_blocking_with_permit(runtime, permit, operation);
        let guard = HiddenTaskGuard {
            task_id: task_id.clone(),
            abort_handle: join_handle.abort_handle(),
            completed: false,
        };
        register_abort_handle(task_id.clone(), guard.abort_handle.clone());

        debug!(
            task_id,
            title = options.title,
            "hidden blocking task started"
        );
        let title = options.title;
        let timeout = options.timeout;
        let wait_handle = runtime.spawn_io(async move {
            match timeout {
                Some(timeout) => tokio::time::timeout(timeout, join_handle)
                    .await
                    .map_err(|_| format!("{title}超时（{} 秒）", timeout.as_secs())),
                None => Ok(join_handle.await),
            }
        });
        let joined = match wait_handle.await {
            Ok(joined) => joined,
            Err(error) => Err(format!("{title}等待任务失败: {error}")),
        };

        if joined.is_err() {
            guard.abort_handle.abort();
        }
        let outcome = match joined {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(error)) => Err(format!("{}任务失败: {error}", options.title)),
            Err(error) => Err(error),
        };

        match &outcome {
            Ok(_) => {
                debug!(
                    task_id,
                    title = options.title,
                    elapsed_ms = started_at.elapsed().as_millis(),
                    "hidden blocking task completed"
                );
                guard.complete(TaskFinishStatus::Completed, None);
            }
            Err(error) => {
                warn!(
                    task_id,
                    title = options.title,
                    elapsed_ms = started_at.elapsed().as_millis(),
                    %error,
                    "hidden blocking task failed"
                );
                guard.complete(TaskFinishStatus::Error, Some(error.clone()));
            }
        }

        outcome
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;

    use super::*;
    use crate::tasks::task_manager::render_snapshots_limited;

    fn initialize_test_runtime() {
        initialize_app_runtime().expect("application runtime should initialize");
    }

    #[test]
    fn hidden_blocking_task_can_be_awaited_without_tokio_context() {
        initialize_test_runtime();
        let value = futures::executor::block_on(blocking::run(
            BlockingTaskOptions::hidden("非 Tokio 上下文任务测试"),
            || Ok(42),
        ))
        .expect("hidden task should complete outside a Tokio context");

        assert_eq!(value, 42);
    }

    #[tokio::test]
    async fn hidden_blocking_task_returns_result_without_rendering_snapshot() {
        initialize_test_runtime();
        let value = blocking::run(BlockingTaskOptions::hidden("隐藏任务测试"), || Ok(42))
            .await
            .expect("hidden task should complete");

        assert_eq!(value, 42);
        let snapshots = render_snapshots_limited(64, 64, 64);
        assert!(
            snapshots
                .active
                .iter()
                .chain(&snapshots.finished)
                .all(|snapshot| snapshot.title.as_ref() != "隐藏任务测试")
        );
    }

    #[tokio::test]
    async fn hidden_blocking_task_timeout_returns_error() {
        initialize_test_runtime();
        let mut options = BlockingTaskOptions::hidden("超时任务测试");
        options.timeout = Some(Duration::from_millis(1));

        let error = blocking::run(options, || {
            std::thread::sleep(Duration::from_millis(20));
            Ok(())
        })
        .await
        .expect_err("blocking task should time out");

        assert!(error.contains("超时"), "unexpected error: {error}");
    }

    #[test]
    fn cpu_pool_is_lazy_and_shared_by_concurrent_first_users() {
        let runtime = AppRuntime::build().expect("runtime should initialize without the CPU pool");
        assert!(runtime.cpu.get().is_none());

        let gate = Barrier::new(2);
        let (first, second) = std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                gate.wait();
                runtime.cpu_pool().expect("CPU pool should initialize")
            });
            gate.wait();
            let caller = runtime.cpu_pool().expect("CPU pool should be shared");
            (worker.join().expect("CPU initialization should not panic"), caller)
        });
        assert!(std::ptr::eq(first, second));
        assert_eq!(first.current_num_threads(), logical_thread_count().max(1));
        assert_eq!(second.install(|| rayon::current_num_threads()), first.current_num_threads());
    }

    #[test]
    fn background_thread_limit_is_twice_logical_threads() {
        assert_eq!(background_thread_limit(1), 2);
        assert_eq!(background_thread_limit(8), 16);
    }

    #[tokio::test]
    async fn blocking_permit_is_held_until_operation_exits() {
        initialize_test_runtime();
        let runtime = app_runtime().expect("application runtime should exist");
        let semaphore = Arc::new(Semaphore::new(1));
        let permit = Arc::clone(&semaphore)
            .acquire_owned()
            .await
            .expect("test semaphore should remain open");
        let started = Arc::new(Barrier::new(2));
        let finish = Arc::new(Barrier::new(2));
        let join_handle = spawn_blocking_with_permit(runtime, permit, {
            let started = Arc::clone(&started);
            let finish = Arc::clone(&finish);
            move || {
                started.wait();
                finish.wait();
                Ok(())
            }
        });

        started.wait();
        assert_eq!(semaphore.available_permits(), 0);
        finish.wait();
        join_handle
            .await
            .expect("blocking task should join")
            .expect("blocking operation should succeed");
        assert_eq!(semaphore.available_permits(), 1);
    }
}
