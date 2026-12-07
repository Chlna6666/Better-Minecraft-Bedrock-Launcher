pub mod editions;
pub mod game_session;
pub mod instances;
pub mod package_set;
pub mod packages;

pub(crate) fn instance_store() -> anyhow::Result<instances::Store> {
    let root = crate::utils::file_ops::bmcbl_dir();
    let files_dir = root
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Android files directory unavailable"))?;
    instances::Store::open(files_dir)
}

static SYSTEM_LANGUAGE: std::sync::atomic::AtomicU8 =
    std::sync::atomic::AtomicU8::new(crate::i18n::Locale::EnUs.index());

/// Records the Activity configuration's ordered BCP 47 preferences before startup.
pub fn set_system_language(tags: &str) {
    let locale = crate::i18n::Locale::from_preferred_codes(tags.split(','));
    SYSTEM_LANGUAGE.store(locale.index(), std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn system_language() -> &'static str {
    crate::i18n::Locale::from_index(SYSTEM_LANGUAGE.load(std::sync::atomic::Ordering::Relaxed)).code()
}

static SYSTEM_ANIMATIONS_ENABLED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

/// Activity-owned Android animator preference. A zero system scale disables motion.
pub fn set_system_animations_enabled(enabled: bool) {
    SYSTEM_ANIMATIONS_ENABLED.store(enabled, std::sync::atomic::Ordering::Relaxed);
}

pub(crate) fn system_animations_enabled() -> bool {
    SYSTEM_ANIMATIONS_ENABLED.load(std::sync::atomic::Ordering::Relaxed)
}

thread_local! {
    static CONTENT_INSETS: std::cell::RefCell<gpui::Edges<gpui::Pixels>> =
        std::cell::RefCell::default();
    static SURFACE_SIZE: std::cell::Cell<gpui::Size<gpui::Pixels>> =
        std::cell::Cell::new(gpui::Size::default());
    static UI_CONTEXT: std::cell::RefCell<Option<gpui::AsyncApp>> =
        const { std::cell::RefCell::new(None) };
}

pub(crate) fn bind_ui_context(app: gpui::AsyncApp) {
    UI_CONTEXT.with(|current| current.replace(Some(app)));
}

/// Android Activity publishes layout insets in logical pixels on the UI thread.
pub fn set_system_content_insets(top: f32, right: f32, bottom: f32, left: f32) {
    let dimension = |value: f32| gpui::px(if value.is_finite() { value.max(0.) } else { 0. });
    let next = gpui::Edges {
        top: dimension(top),
        right: dimension(right),
        bottom: dimension(bottom),
        left: dimension(left),
    };
    if CONTENT_INSETS.with(|insets| {
        let mut insets = insets.borrow_mut();
        if *insets == next {
            false
        } else {
            *insets = next;
            true
        }
    }) {
        let app = UI_CONTEXT.with(|app| app.borrow().clone());
        if let Some(app) = app {
            let _ = app.update(gpui::App::refresh_windows);
        }
    }
}

pub(crate) fn content_insets() -> gpui::Edges<gpui::Pixels> {
    CONTENT_INSETS.with(|insets| insets.borrow().clone())
}

/// The Activity publishes physical surface size divided by the current Android density.
pub fn set_surface_size(width: f32, height: f32) {
    SURFACE_SIZE.with(|size| size.set(gpui::size(gpui::px(width), gpui::px(height))));
}

pub(crate) fn content_width() -> gpui::Pixels {
    content_size(SURFACE_SIZE.with(std::cell::Cell::get)).width
}

pub(crate) fn compact_height() -> bool {
    let height = content_size(SURFACE_SIZE.with(std::cell::Cell::get)).height;
    height > gpui::px(0.) && height < gpui::px(380.)
}

pub(crate) fn content_size(extent: gpui::Size<gpui::Pixels>) -> gpui::Size<gpui::Pixels> {
    let insets = content_insets();
    gpui::size(
        (extent.width - insets.left - insets.right).max(gpui::px(0.)),
        (extent.height - insets.top - insets.bottom).max(gpui::px(0.)),
    )
}

/// Starts the actual BMCBL UI on the Activity's GPUI thread.
pub fn start(files: &std::path::Path) -> anyhow::Result<gpui::Application> {
    crate::utils::file_ops::init_android_root(files)?;
    let runtime = crate::tasks::runtime::initialize_app_runtime()?;
    crate::utils::file_ops::create_initial_directories();
    let mut config = crate::config::settings::initialize_cache()?;
    // APK updates belong to the installer, not the desktop self-updater.
    config.launcher.auto_check_updates = false;
    config.launcher.debug = false;
    crate::core::bedrock_auth::initialize();
    let bootstrap = runtime.block_on(crate::app::AppBootstrap::from_config(config, crate::launch::LaunchMode::Main));
    crate::app::run_android(bootstrap)
}

/// Android tears down the Activity without exiting the native process.
pub fn flush_settings() {
    crate::config::settings::flush_now();
}


/// App-private, platform-encrypted credentials. No plaintext storage fallback.
pub trait CredentialStore: Send + Sync {
    fn read(&self, name: &str) -> anyhow::Result<Option<Vec<u8>>>;
    fn write(&self, name: &str, secret: &[u8]) -> anyhow::Result<()>;
    fn delete(&self, name: &str) -> anyhow::Result<()>;
}

static CREDENTIALS: std::sync::OnceLock<Box<dyn CredentialStore>> = std::sync::OnceLock::new();

pub fn install_credentials(store: Box<dyn CredentialStore>) {
    let _ = CREDENTIALS.set(store);
}

pub(crate) fn credentials() -> Option<&'static dyn CredentialStore> {
    CREDENTIALS.get().map(Box::as_ref)
}
