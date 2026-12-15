//! 跨平台结构化诊断日志总线与 `tracing` 订阅桥接。

use std::cell::RefCell;
use std::fmt;
use std::sync::{Arc, OnceLock, RwLock};

/// `emit_diagnostic` 发出结构化事件时使用的固定 `tracing` target。
const DIAGNOSTICS_TARGET: &str = "spooky.diagnostics";

/// 线程安全的诊断接收端共享槽位类型。
type SinkSlot = Arc<RwLock<Option<Arc<dyn DiagnosticsSink>>>>;

/// 全局宿主诊断回调槽位。
static GLOBAL_SINK: OnceLock<SinkSlot> = OnceLock::new();

/// 确保全局默认 `tracing` 订阅者只幂等安装一次。
static GLOBAL_SUBSCRIBER_INSTALLED: OnceLock<()> = OnceLock::new();

thread_local! {
    /// 在 `emit_diagnostic` 调用 `tracing::event!` 期间暂存完整结构化载荷。
    static PENDING_DIAGNOSTIC: RefCell<Option<PendingStructuredDiagnostic>> = const {
        RefCell::new(None)
    };
}

/// 诊断日志级别，与宿主的 OSLog / 平台日志语义对齐。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticLevel {
    /// 调试级细节日志。
    Debug,

    /// 常规运行信息。
    Info,

    /// 需要关注但不一定构成错误的提示（对应 `tracing::Level::WARN`）。
    Notice,

    /// 错误级事件。
    Error,
}

/// 带隐私边界标记的字段值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiagnosticField {
    /// 可公开记录的字段（如错误码、子命令名、状态名）。
    Public(String),

    /// 涉及用户路径或主机信息的私有字段，由宿主按隐私策略脱敏或标记。
    Private(String),
}

/// 单条结构化诊断字段条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosticEntry {
    /// 字段标签名（原始 `tracing` 字段已剥离 `"private_"` 前缀）。
    pub label: String,

    /// 携带公开或私有分类标记的字段值。
    pub value: DiagnosticField,
}

/// 宿主实现的结构化诊断接收端接口。
pub trait DiagnosticsSink: Send + Sync {
    /// 接收一条完成分级与隐私字段归类的诊断日志。
    fn log(
        &self,
        category: &str,
        level: DiagnosticLevel,
        message: &str,
        fields: &[DiagnosticEntry],
    );
}

/// 轻量自定义 `tracing::Subscriber`，将结构化诊断与常规 `tracing` 事件路由至宿主回调。
pub struct SpookyTracingSubscriber {
    /// 当前订阅者绑定的诊断接收端槽位。
    sink_slot: SinkSlot,
}

impl SpookyTracingSubscriber {
    /// 创建绑定独立接收端的订阅者实例，适用于测试中配合 `tracing::subscriber::with_default` 隔离运行。
    pub fn with_sink(sink: Arc<dyn DiagnosticsSink>) -> Self {
        // 确保全局默认订阅者已安装，防止并行线程在无订阅者时将事件点缓存为永久禁用。
        ensure_global_subscriber_installed();

        Self {
            sink_slot: Arc::new(RwLock::new(Some(sink))),
        }
    }

    /// 检查当前是否存在活跃接收端，不克隆引用。
    fn has_sink(&self) -> bool {
        self.sink_slot
            .read()
            .ok()
            .is_some_and(|guard| guard.is_some())
    }

    /// 克隆接收端句柄并立即释放读锁，避免持锁期间执行外部回调引发死锁。
    fn current_sink(&self) -> Option<Arc<dyn DiagnosticsSink>> {
        let guard = self.sink_slot.read().ok()?;
        guard.as_ref().map(Arc::clone)
    }
}

impl fmt::Debug for SpookyTracingSubscriber {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SpookyTracingSubscriber")
            .field("has_sink", &self.has_sink())
            .finish()
    }
}

impl tracing::Subscriber for SpookyTracingSubscriber {
    fn register_callsite(
        &self,
        _metadata: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        // 接收端可在运行期动态安装或替换，返回 `sometimes` 避免事件点被永久缓存为禁用。
        tracing::subscriber::Interest::sometimes()
    }

    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        self.has_sink()
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        let Some(sink) = self.current_sink() else {
            return;
        };

        if event.metadata().target() == DIAGNOSTICS_TARGET
            && let Some(pending) = take_pending_diagnostic()
        {
            sink.log(
                &pending.category,
                pending.level,
                &pending.message,
                &pending.fields,
            );

            return;
        }

        let mut visitor = DiagnosticFieldVisitor::default();
        event.record(&mut visitor);

        let level = map_tracing_level(*event.metadata().level());
        let category = event.metadata().target();
        let message = visitor.message.unwrap_or_default();

        sink.log(category, level, &message, &visitor.fields);
    }

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

/// 注册或清除全局诊断日志接收端，并幂等安装全局默认 `tracing` 订阅者。
pub fn install_diagnostics_sink(sink: Option<Arc<dyn DiagnosticsSink>>) {
    if let Ok(mut guard) = global_sink_slot().write() {
        *guard = sink;
    }

    ensure_global_subscriber_installed();
}

/// 发射一条带类别、级别与隐私字段分类的结构化诊断日志。
pub fn emit_diagnostic(
    category: &str,
    level: DiagnosticLevel,
    message: &str,
    fields: &[DiagnosticEntry],
) {
    let payload = PendingStructuredDiagnostic {
        category: category.to_owned(),
        level,
        message: message.to_owned(),
        fields: fields.to_vec(),
    };

    let _guard = PendingDiagnosticGuard::install(payload);

    match level {
        DiagnosticLevel::Debug => tracing::debug!(
            target: DIAGNOSTICS_TARGET,
            category,
            message,
        ),

        DiagnosticLevel::Info => tracing::info!(
            target: DIAGNOSTICS_TARGET,
            category,
            message,
        ),

        DiagnosticLevel::Notice => tracing::warn!(
            target: DIAGNOSTICS_TARGET,
            category,
            message,
        ),

        DiagnosticLevel::Error => tracing::error!(
            target: DIAGNOSTICS_TARGET,
            category,
            message,
        ),
    }
}

/// 暂存于线程局部存储中的结构化诊断载荷。
struct PendingStructuredDiagnostic {
    /// 诊断类别名称。
    category: String,

    /// 诊断日志级别。
    level: DiagnosticLevel,

    /// 消息正文。
    message: String,

    /// 已分类隐私边界的字段集合。
    fields: Vec<DiagnosticEntry>,
}

/// RAII 守卫，确保线程局部暂存载荷在作用域结束或异常展开时恢复原状。
struct PendingDiagnosticGuard {
    /// 安装当前载荷前线程局部槽位中已有的旧值。
    previous: Option<PendingStructuredDiagnostic>,
}

impl PendingDiagnosticGuard {
    /// 将新载荷写入线程局部槽位并保存旧值。
    fn install(payload: PendingStructuredDiagnostic) -> Self {
        let previous = PENDING_DIAGNOSTIC.with(|slot| slot.borrow_mut().replace(payload));
        Self { previous }
    }
}

impl Drop for PendingDiagnosticGuard {
    fn drop(&mut self) {
        let previous = self.previous.take();

        PENDING_DIAGNOSTIC.with(|slot| {
            *slot.borrow_mut() = previous;
        });
    }
}

/// 从 `tracing::Event` 收集消息正文并按 `"private_"` 前缀划分隐私字段的访问器。
#[derive(Default)]
struct DiagnosticFieldVisitor {
    /// 提取出的 `message` 字段值。
    message: Option<String>,

    /// 除 `message` 之外的公开与私有字段列表。
    fields: Vec<DiagnosticEntry>,
}

impl DiagnosticFieldVisitor {
    /// 根据字段名分发消息正文与公开 / 私有字段。
    fn push_field(&mut self, name: &str, value: String) {
        if name == "message" {
            self.message = Some(value);
            return;
        }

        if let Some(label) = name.strip_prefix("private_") {
            self.fields.push(DiagnosticEntry {
                label: label.to_owned(),
                value: DiagnosticField::Private(value),
            });

            return;
        }

        self.fields.push(DiagnosticEntry {
            label: name.to_owned(),
            value: DiagnosticField::Public(value),
        });
    }
}

impl tracing::field::Visit for DiagnosticFieldVisitor {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.push_field(field.name(), value.to_owned());
    }

    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
        self.push_field(field.name(), format!("{value:?}"));
    }
}

/// 获取全局共享的诊断回调槽位。
fn global_sink_slot() -> &'static SinkSlot {
    GLOBAL_SINK.get_or_init(|| Arc::new(RwLock::new(None)))
}

/// 幂等安装全局默认 `SpookyTracingSubscriber`，避免并发线程在无订阅者时将事件点缓存为永久禁用。
fn ensure_global_subscriber_installed() {
    GLOBAL_SUBSCRIBER_INSTALLED.get_or_init(|| {
        let subscriber = SpookyTracingSubscriber {
            sink_slot: Arc::clone(global_sink_slot()),
        };

        let _ = tracing::subscriber::set_global_default(subscriber);
    });
}

/// 取出当前线程暂存的结构化诊断载荷。
fn take_pending_diagnostic() -> Option<PendingStructuredDiagnostic> {
    PENDING_DIAGNOSTIC.with(|slot| slot.borrow_mut().take())
}

/// 将 `tracing::Level` 映射为 `DiagnosticLevel`。
fn map_tracing_level(level: tracing::Level) -> DiagnosticLevel {
    match level {
        tracing::Level::TRACE | tracing::Level::DEBUG => DiagnosticLevel::Debug,
        tracing::Level::INFO => DiagnosticLevel::Info,
        tracing::Level::WARN => DiagnosticLevel::Notice,
        tracing::Level::ERROR => DiagnosticLevel::Error,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// 单条捕获到的诊断日志快照。
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct RecordedLog {
        /// 日志类别。
        category: String,

        /// 日志级别。
        level: DiagnosticLevel,

        /// 日志消息正文。
        message: String,

        /// 附带的公开与私有字段。
        fields: Vec<DiagnosticEntry>,
    }

    /// 用于隔离测试的内存诊断接收端。
    #[derive(Default)]
    struct MemorySink {
        /// 已记录的日志列表。
        logs: Mutex<Vec<RecordedLog>>,
    }

    impl MemorySink {
        /// 取出目前已记录的全部日志快照。
        fn snapshot(&self) -> Vec<RecordedLog> {
            self.logs.lock().expect("test lock should succeed").clone()
        }
    }

    impl DiagnosticsSink for MemorySink {
        fn log(
            &self,
            category: &str,
            level: DiagnosticLevel,
            message: &str,
            fields: &[DiagnosticEntry],
        ) {
            let mut guard = self.logs.lock().expect("test lock should succeed");

            guard.push(RecordedLog {
                category: category.to_owned(),
                level,
                message: message.to_owned(),
                fields: fields.to_vec(),
            });
        }
    }

    #[test]
    fn maps_tracing_macros_and_private_field_prefixes() {
        let sink = Arc::new(MemorySink::default());
        let subscriber =
            SpookyTracingSubscriber::with_sink(Arc::clone(&sink) as Arc<dyn DiagnosticsSink>);

        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(
                target: "spooky.ssh",
                subcommand = "status",
                private_host = "prod-box",
                "连接已建立"
            );

            tracing::warn!(
                target: "spooky.executor",
                exit_code = 128,
                "命令返回非零退出码"
            );

            tracing::error!(
                target: "spooky.relay",
                private_socket = "/tmp/cb.sock",
                "回调通道关闭"
            );
        });

        let logs = sink.snapshot();
        assert_eq!(logs.len(), 3);

        assert_eq!(logs[0].category, "spooky.ssh");
        assert_eq!(logs[0].level, DiagnosticLevel::Info);
        assert_eq!(logs[0].message, "连接已建立");
        assert_eq!(
            logs[0].fields,
            vec![
                DiagnosticEntry {
                    label: "subcommand".to_owned(),
                    value: DiagnosticField::Public("status".to_owned()),
                },
                DiagnosticEntry {
                    label: "host".to_owned(),
                    value: DiagnosticField::Private("prod-box".to_owned()),
                },
            ]
        );

        assert_eq!(logs[1].category, "spooky.executor");
        assert_eq!(logs[1].level, DiagnosticLevel::Notice);
        assert_eq!(logs[1].message, "命令返回非零退出码");
        assert_eq!(
            logs[1].fields,
            vec![DiagnosticEntry {
                label: "exit_code".to_owned(),
                value: DiagnosticField::Public("128".to_owned()),
            }]
        );

        assert_eq!(logs[2].category, "spooky.relay");
        assert_eq!(logs[2].level, DiagnosticLevel::Error);
        assert_eq!(logs[2].message, "回调通道关闭");
        assert_eq!(
            logs[2].fields,
            vec![DiagnosticEntry {
                label: "socket".to_owned(),
                value: DiagnosticField::Private("/tmp/cb.sock".to_owned()),
            }]
        );
    }

    #[test]
    fn emit_diagnostic_preserves_structured_fields_and_cleans_tls() {
        let sink = Arc::new(MemorySink::default());
        let subscriber =
            SpookyTracingSubscriber::with_sink(Arc::clone(&sink) as Arc<dyn DiagnosticsSink>);

        let input_fields = vec![
            DiagnosticEntry {
                label: "operation".to_owned(),
                value: DiagnosticField::Public("fetch".to_owned()),
            },
            DiagnosticEntry {
                label: "repository".to_owned(),
                value: DiagnosticField::Private("/Users/dev/repo".to_owned()),
            },
        ];

        tracing::subscriber::with_default(subscriber, || {
            emit_diagnostic(
                "GitRunner",
                DiagnosticLevel::Notice,
                "远端操作等待取消",
                &input_fields,
            );

            // 验证紧随其后的普通 `tracing` 事件不会被上一次的结构化载荷污染。
            tracing::debug!(target: "GitRunner", "后续普通事件");
        });

        let logs = sink.snapshot();
        assert_eq!(logs.len(), 2);

        assert_eq!(logs[0].category, "GitRunner");
        assert_eq!(logs[0].level, DiagnosticLevel::Notice);
        assert_eq!(logs[0].message, "远端操作等待取消");
        assert_eq!(logs[0].fields, input_fields);

        assert_eq!(logs[1].category, "GitRunner");
        assert_eq!(logs[1].level, DiagnosticLevel::Debug);
        assert_eq!(logs[1].message, "后续普通事件");
        assert!(logs[1].fields.is_empty());
    }
}
