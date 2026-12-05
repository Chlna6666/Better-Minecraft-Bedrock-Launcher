#![doc = "Desktop application framework for the egpui GUI stack."]
#![deny(missing_docs)]

#[cfg(all(
    feature = "desktop",
    any(
        windows,
        target_os = "linux",
        target_os = "macos",
        target_os = "freebsd"
    )
))]
pub mod desktop;
mod durable;
mod durable_workflow;
#[cfg(feature = "gpui-integration")]
mod host;
pub mod i18n;
mod lifecycle;
mod resources;
mod runtime;
mod service_registry;
#[cfg(feature = "gpui-integration")]
mod task_bridge;
#[cfg(feature = "gpui-integration")]
mod ui;

pub use durable::{
    DurableTaskId, DurableTaskIdError, DurableTaskPhase, DurableTaskRecord, DurableTaskRecovery,
    DurableTaskStore, DurableTaskStoreError, FileDurableTaskStore, recover_interrupted_tasks,
};
pub use durable_workflow::{
    DurableTaskCompletion, DurableTaskHandler, DurableWorkflowCoordinator, DurableWorkflowError,
};
pub use egpui_manifest as manifest;
#[cfg(feature = "gpui-integration")]
pub use gpui;
#[cfg(feature = "gpui-integration")]
pub use host::{ApplicationContext, ApplicationHost, HostConfig, HostError};
pub use i18n::{
    CatalogRegistration, I18nCatalog, I18nError, I18nService, LocaleDirection, LocaleSnapshot,
    MessageArguments, MessageValue,
};
pub use lifecycle::{ApplicationLifecycle, LifecycleState};
#[cfg(feature = "gpui-integration")]
pub use resources::ResolverAssetSource;
pub use resources::{
    DirectoryResourcePack, MemoryResourcePack, ResourceHandle, ResourceId, ResourceIdError,
    ResourceMetadata, ResourcePack, ResourceResolver, ResourceResolverError, ResourceSource,
};
pub use runtime::{
    AppTask, ApplicationRuntime, BlockingTaskOptions, DefaultRuntimeProvider, RuntimeConfig,
    RuntimeError, RuntimeProvider, ScheduledTask, ShutdownReport, ShutdownToken, TaskCancellation,
    TaskError, TaskOutcome, TaskScope,
};
pub use service_registry::{ServiceRegistry, ServiceRegistryError};
#[cfg(feature = "gpui-integration")]
pub use task_bridge::{
    UiTaskBridge, UiTaskExecutionError, UiTaskFailure, UiTaskFailureKind, UiTaskProgress,
    UiTaskReporter, UiTaskTerminal, UiTaskUpdate,
};
pub use tokio_util::sync::CancellationToken;
#[cfg(feature = "gpui-integration")]
pub use ui::{
    UiBridgeConfig, UiCallError, UiDispatchError, UiEntityUpdateError, UiHandle, UiQueueState,
    UiSnapshotBridge, UiStreamBridge,
};
