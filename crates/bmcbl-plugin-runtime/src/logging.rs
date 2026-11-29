//! 插件日志桥：把 guest 的 `host-log` 调用变成以 `plugin::<id>[::<module>]`
//! 为 target 的 tracing 事件。
//!
//! target 前缀由宿主按 manifest 绑定的 plugin id 生成，guest 只能追加受控的
//! 模块段；因此第三方插件不能伪造 `bmcbl::*`、`gpui::*` 或其它插件的命名空间。
//! metadata（每个 target、每个 level 一份）只创建一次并缓存，避免每条日志
//! 重新构造 target 或分配调用点。

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::OnceLock;

use tracing::callsite::{Callsite, Identifier};
use tracing::field::{FieldSet, Value};
use tracing::metadata::{Kind, Metadata};
use tracing::subscriber::Interest;
use tracing::{Event, Level};

use crate::bindings::bmcbl::plugin::types::LogLevel;

/// 事件只有一个字段：格式化后的消息文本。
const MESSAGE_FIELD: &str = "message";
const FIELD_NAMES: &[&str] = &[MESSAGE_FIELD];
const LEVELS: [Level; 4] = [Level::DEBUG, Level::INFO, Level::WARN, Level::ERROR];

/// 模块段的长度/深度上限，防止一条日志把 target 撑成任意长字符串。
const MAX_MODULE_BYTES: usize = 64;
const MAX_MODULE_SEGMENTS: usize = 4;
const MAX_MODULE_SEGMENT_BYTES: usize = 24;
/// 缓存的上限；与 SDK 侧的过滤缓存保持一致。超出的模块回落到插件基础
/// target，避免 guest 用动态模块名无限泄漏 target。
const MAX_CACHED_MODULES: usize = 128;

const fn level_index(level: LogLevel) -> usize {
    match level {
        LogLevel::Debug => 0,
        LogLevel::Info => 1,
        LogLevel::Warn => 2,
        LogLevel::Error => 3,
    }
}

/// 每个 target + level 对应的静态调用点。
///
/// tracing 的事件宏要求编译期静态的 target，而插件 id 和模块名都是运行期
/// 才知道的，因此这里为缓存的 target 手工构造 `Metadata` 并通过
/// `Dispatch::event` 派发。`Metadata` 必须 `'static`，所以调用点随插件首次
/// 使用该模块时泄漏一次；插件数量与模块数量都由宿主代码界定，可接受。
struct PluginCallsite {
    metadata: OnceLock<Metadata<'static>>,
}

impl PluginCallsite {
    fn new(target: &'static str, level: Level) -> &'static Self {
        let callsite: &'static Self = Box::leak(Box::new(Self {
            metadata: OnceLock::new(),
        }));
        let fields = FieldSet::new(FIELD_NAMES, Identifier(callsite));
        let metadata = Metadata::new(
            "plugin_log",
            target,
            level,
            None,
            None,
            None,
            fields,
            Kind::EVENT,
        );
        let _ = callsite.metadata.set(metadata);
        callsite
    }

    #[allow(
        clippy::needless_arbitrary_self_type,
        reason = "event metadata outlives the plugin instance, so it must be returned as 'static"
    )]
    fn metadata_static(self: &'static Self) -> &'static Metadata<'static> {
        self.metadata
            .get()
            .expect("plugin log callsite is initialized in PluginCallsite::new")
    }
}

impl Callsite for PluginCallsite {
    fn set_interest(&self, _interest: Interest) {}

    fn metadata(&self) -> &Metadata<'_> {
        self.metadata
            .get()
            .expect("plugin log callsite is initialized in PluginCallsite::new")
    }
}

/// 一个 target 的四种 level 事件定义；同一个模块共享同一组 metadata。
struct Namespace {
    events: [&'static PluginCallsite; 4],
}

impl Namespace {
    fn new(target: &'static str) -> &'static Self {
        Box::leak(Box::new(Self {
            events: LEVELS.map(|level| PluginCallsite::new(target, level)),
        }))
    }
}

/// 宿主为单个插件实例持有的日志命名空间。
pub(crate) struct PluginLog {
    plugin_id: String,
    base: &'static Namespace,
    modules: RefCell<HashMap<String, &'static Namespace>>,
    invalid_module_warned: Cell<bool>,
}

impl PluginLog {
    pub(crate) fn new(plugin_id: &str) -> Self {
        let target: &'static str = Box::leak(format!("plugin::{plugin_id}").into_boxed_str());
        Self {
            plugin_id: plugin_id.to_owned(),
            base: Namespace::new(target),
            modules: RefCell::new(HashMap::new()),
            invalid_module_warned: Cell::new(false),
        }
    }

    /// 派发一条插件日志并返回宿主是否记录该行。
    ///
    /// 插件效果日志（GUI 日志页）与 tracing 共用同一过滤结果，guest 侧才能
    /// 安全地在格式化前跳过被过滤的行。没有安装 subscriber（测试、日志初始化
    /// 前）时不视为过滤，保留效果日志。
    pub(crate) fn emit(&self, level: LogLevel, module: &str, message: &str) -> bool {
        let namespace = self.namespace(module);
        let metadata = namespace.events[level_index(level)].metadata_static();
        tracing::dispatcher::get_default(|dispatch| {
            if dispatch.is::<tracing::subscriber::NoSubscriber>() {
                return true;
            }
            if !dispatch.enabled(metadata) {
                return false;
            }
            let field = metadata
                .fields()
                .field(MESSAGE_FIELD)
                .expect("plugin log field set contains the message field");
            let message: &dyn Value = &message;
            let values = [(&field, Some(message))];
            let values = metadata.fields().value_set(&values);
            dispatch.event(&Event::new(metadata, &values));
            true
        })
    }

    /// 查询宿主过滤器是否会记录该 `(level, module)`。
    pub(crate) fn is_enabled(&self, level: LogLevel, module: &str) -> bool {
        let metadata = self.namespace(module).events[level_index(level)].metadata_static();
        tracing::dispatcher::get_default(|dispatch| {
            dispatch.is::<tracing::subscriber::NoSubscriber>() || dispatch.enabled(metadata)
        })
    }

    fn namespace(&self, module: &str) -> &'static Namespace {
        if module.is_empty() {
            return self.base;
        }
        if !valid_module(module) {
            self.warn_invalid_module(module);
            return self.base;
        }
        {
            let modules = self.modules.borrow();
            if let Some(namespace) = modules.get(module) {
                return namespace;
            }
            if modules.len() >= MAX_CACHED_MODULES {
                return self.base;
            }
        }

        let target: &'static str =
            Box::leak(format!("plugin::{}::{module}", self.plugin_id).into_boxed_str());
        let namespace = Namespace::new(target);
        self.modules
            .borrow_mut()
            .insert(module.to_owned(), namespace);
        namespace
    }

    fn warn_invalid_module(&self, module: &str) {
        if self.invalid_module_warned.replace(true) {
            return;
        }
        tracing::warn!(
            plugin_id = %self.plugin_id,
            module = %module,
            "plugin log module rejected; using the plugin base target"
        );
    }
}

/// 模块名必须是一到四段小写 ASCII 标识符，用 `::` 分隔。
fn valid_module(module: &str) -> bool {
    if module.is_empty() || module.len() > MAX_MODULE_BYTES {
        return false;
    }
    let mut segments = 0_usize;
    for segment in module.split("::") {
        segments += 1;
        if segments > MAX_MODULE_SEGMENTS
            || segment.is_empty()
            || segment.len() > MAX_MODULE_SEGMENT_BYTES
            || !segment.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_' || byte == b'-'
            })
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    use tracing_subscriber::fmt::MakeWriter;

    use super::*;

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    struct CaptureWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for CaptureWriter {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            self.0
                .lock()
                .expect("capture lock")
                .extend_from_slice(buffer);
            Ok(buffer.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'writer> MakeWriter<'writer> for Capture {
        type Writer = CaptureWriter;

        fn make_writer(&'writer self) -> Self::Writer {
            CaptureWriter(Arc::clone(&self.0))
        }
    }

    impl Capture {
        fn text(&self) -> String {
            String::from_utf8(self.0.lock().expect("capture lock").clone())
                .expect("log capture is utf-8")
        }
    }

    fn subscriber(capture: &Capture) -> impl tracing::Subscriber + Send + Sync {
        tracing_subscriber::fmt()
            .with_env_filter("info,plugin::demo::chunk=debug")
            .with_writer(capture.clone())
            .with_ansi(false)
            .with_target(true)
            .finish()
    }

    #[test]
    fn env_filter_selects_plugin_modules_independently() {
        let capture = Capture::default();
        tracing::subscriber::with_default(subscriber(&capture), || {
            let demo = PluginLog::new("demo");
            demo.emit(LogLevel::Debug, "chunk", "chunk detail");
            demo.emit(LogLevel::Debug, "", "base detail");
            assert!(demo.is_enabled(LogLevel::Debug, "chunk"));
            assert!(!demo.is_enabled(LogLevel::Debug, ""));

            let other = PluginLog::new("other");
            other.emit(LogLevel::Debug, "", "other detail");
            other.emit(LogLevel::Info, "", "other info");
        });

        let text = capture.text();
        assert!(text.contains("plugin::demo::chunk: chunk detail"), "{text}");
        assert!(!text.contains("base detail"), "{text}");
        assert!(!text.contains("other detail"), "{text}");
        assert!(text.contains("plugin::other: other info"), "{text}");
    }

    #[test]
    fn module_segments_stay_inside_the_plugin_target() {
        let capture = Capture::default();
        tracing::subscriber::with_default(subscriber(&capture), || {
            let demo = PluginLog::new("demo");
            demo.emit(LogLevel::Info, "world::terrain", "nested module");
            demo.emit(LogLevel::Info, "bmcbl", "namespaced, not host");
            demo.emit(LogLevel::Info, "Bad::Target", "invalid module");
            demo.emit(LogLevel::Info, "a::b::c::d::e", "too many segments");
        });

        let text = capture.text();
        assert!(
            text.contains("plugin::demo::world::terrain: nested module"),
            "{text}"
        );
        assert!(
            text.contains("plugin::demo::bmcbl: namespaced, not host"),
            "{text}"
        );
        // 非法模块退化为插件基础 target，且不可能出现在 host/其它插件的 target 下。
        assert!(text.contains("plugin::demo: invalid module"), "{text}");
        assert!(text.contains("plugin::demo: too many segments"), "{text}");
        assert!(!text.contains("plugin::demo::Bad"), "{text}");
        assert!(!text.contains("plugin::demo::a::"), "{text}");
        assert!(!text.contains("bmcbl::plugin"), "{text}");
    }

    #[test]
    fn missing_subscriber_keeps_effects_enabled() {
        let log = PluginLog::new("demo");
        assert!(log.is_enabled(LogLevel::Debug, ""));
        assert!(log.emit(LogLevel::Debug, "world", "kept without a subscriber"));
    }

    #[test]
    fn base_target_is_not_implicitly_enabled() {
        let capture = Capture::default();
        tracing::subscriber::with_default(subscriber(&capture), || {
            let demo = PluginLog::new("demo");
            assert!(!demo.is_enabled(LogLevel::Debug, ""));
            assert!(demo.is_enabled(LogLevel::Info, ""));
        });
        assert!(capture.text().is_empty(), "{}", capture.text());
    }
}
