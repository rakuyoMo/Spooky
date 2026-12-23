//! 加密哈希、随机数、raw deflate 解压与结构化诊断日志的 UniFFI 导出层。

use std::fmt;
use std::sync::{Arc, Mutex};

use spooky_core::foundation::{
    self, DiagnosticEntry, DiagnosticField, DiagnosticLevel, DiagnosticsSink, FoundationError,
    RawDeflateInflater,
};

/// 基础设施操作失败时的 FFI 错误类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Error)]
pub enum FfiFoundationError {
    /// 系统安全随机源生成字节失败。
    RandomGenerationFailed,

    /// raw deflate 流格式错误、遇到意外结束块或解压器状态锁中毒。
    DecompressionFailed,
}

impl fmt::Display for FfiFoundationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::RandomGenerationFailed => "random generation failed",
            Self::DecompressionFailed => "decompression failed",
        };

        formatter.write_str(message)
    }
}

impl std::error::Error for FfiFoundationError {}

impl From<FoundationError> for FfiFoundationError {
    fn from(error: FoundationError) -> Self {
        match error {
            FoundationError::RandomGenerationFailed => Self::RandomGenerationFailed,
            FoundationError::DecompressionFailed => Self::DecompressionFailed,
        }
    }
}

/// 跨分片维护压缩上下文的 raw deflate 解压器 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiRawDeflateInflater {
    /// 线程安全的内部解压状态机。
    inner: Mutex<RawDeflateInflater>,
}

#[uniffi::export]
impl FfiRawDeflateInflater {
    /// 创建初始化完成的 raw deflate 解压器实例。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(RawDeflateInflater::new()),
        })
    }

    /// 解压一段同步刷新的压缩分片并返回当前已完整产出的明文字节。
    pub fn inflate(&self, data: Vec<u8>) -> Result<Vec<u8>, FfiFoundationError> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| FfiFoundationError::DecompressionFailed)?;

        guard.inflate(&data).map_err(Into::into)
    }
}

impl Default for FfiRawDeflateInflater {
    fn default() -> Self {
        Self {
            inner: Mutex::new(RawDeflateInflater::new()),
        }
    }
}

/// 按顺序对多个字节切片执行增量 SHA-256 摘要计算。
#[uniffi::export]
pub fn foundation_sha256_chunks(chunks: Vec<Vec<u8>>) -> Vec<u8> {
    foundation::sha256_chunks(&chunks).to_vec()
}

/// 从系统安全随机源生成指定长度的随机字节序列。
#[uniffi::export]
pub fn foundation_random_bytes(count: u32) -> Result<Vec<u8>, FfiFoundationError> {
    let len = usize::try_from(count).map_err(|_| FfiFoundationError::RandomGenerationFailed)?;
    foundation::random_bytes(len).map_err(Into::into)
}

/// 对诊断文本执行脱敏：清除凭据、令牌、邮箱、IP 地址、主目录路径与独立用户名。
#[uniffi::export]
pub fn foundation_redact_diagnostic(text: String, home: String, user_name: String) -> String {
    foundation::redact_diagnostic(&text, &home, &user_name)
}

/// 诊断日志级别的 FFI 表示。
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum FfiDiagnosticLevel {
    /// 调试级细节日志。
    Debug,

    /// 常规运行信息。
    Info,

    /// 需要关注但不一定构成错误的提示。
    Notice,

    /// 错误级事件。
    Error,
}

impl From<DiagnosticLevel> for FfiDiagnosticLevel {
    fn from(level: DiagnosticLevel) -> Self {
        match level {
            DiagnosticLevel::Debug => Self::Debug,
            DiagnosticLevel::Info => Self::Info,
            DiagnosticLevel::Notice => Self::Notice,
            DiagnosticLevel::Error => Self::Error,
        }
    }
}

impl From<FfiDiagnosticLevel> for DiagnosticLevel {
    fn from(level: FfiDiagnosticLevel) -> Self {
        match level {
            FfiDiagnosticLevel::Debug => Self::Debug,
            FfiDiagnosticLevel::Info => Self::Info,
            FfiDiagnosticLevel::Notice => Self::Notice,
            FfiDiagnosticLevel::Error => Self::Error,
        }
    }
}

/// 带隐私边界标记的字段值 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiDiagnosticField {
    /// 可公开记录的字段内容。
    Public(String),

    /// 涉及用户路径或主机信息的私有字段内容。
    Private(String),
}

impl From<DiagnosticField> for FfiDiagnosticField {
    fn from(field: DiagnosticField) -> Self {
        match field {
            DiagnosticField::Public(value) => Self::Public(value),
            DiagnosticField::Private(value) => Self::Private(value),
        }
    }
}

impl From<FfiDiagnosticField> for DiagnosticField {
    fn from(field: FfiDiagnosticField) -> Self {
        match field {
            FfiDiagnosticField::Public(value) => Self::Public(value),
            FfiDiagnosticField::Private(value) => Self::Private(value),
        }
    }
}

/// 单条结构化诊断字段条目的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiagnosticEntry {
    /// 字段标签名。
    pub label: String,

    /// 携带公开或私有分类标记的字段值。
    pub value: FfiDiagnosticField,
}

impl From<DiagnosticEntry> for FfiDiagnosticEntry {
    fn from(entry: DiagnosticEntry) -> Self {
        Self {
            label: entry.label,
            value: entry.value.into(),
        }
    }
}

impl From<FfiDiagnosticEntry> for DiagnosticEntry {
    fn from(entry: FfiDiagnosticEntry) -> Self {
        Self {
            label: entry.label,
            value: entry.value.into(),
        }
    }
}

/// 宿主实现的结构化诊断接收端回调接口。
#[uniffi::export(callback_interface)]
pub trait FfiDiagnosticsSink: Send + Sync {
    /// 接收一条完成分级与隐私字段归类的诊断日志。
    fn log(
        &self,
        category: String,
        level: FfiDiagnosticLevel,
        message: String,
        fields: Vec<FfiDiagnosticEntry>,
    );
}

/// 注册或清除全局诊断日志接收端，并幂等安装全局默认 `tracing` 订阅者。
#[uniffi::export]
pub fn install_diagnostics_sink(sink: Option<Box<dyn FfiDiagnosticsSink>>) {
    let core_sink = sink
        .map(|inner| Arc::new(FfiDiagnosticsSinkAdapter::new(inner)) as Arc<dyn DiagnosticsSink>);

    foundation::install_diagnostics_sink(core_sink);
}

/// 发射一条带类别、级别与隐私字段分类的结构化诊断日志。
#[uniffi::export]
pub fn emit_diagnostic(
    category: String,
    level: FfiDiagnosticLevel,
    message: String,
    fields: Vec<FfiDiagnosticEntry>,
) {
    let core_fields: Vec<DiagnosticEntry> = fields.into_iter().map(Into::into).collect();
    foundation::emit_diagnostic(&category, level.into(), &message, &core_fields);
}

/// 将 `FfiDiagnosticsSink` 回调接口适配为 `spooky_core::foundation::DiagnosticsSink`。
pub(crate) struct FfiDiagnosticsSinkAdapter {
    /// 宿主侧提供的回调实现对象。
    inner: Box<dyn FfiDiagnosticsSink>,
}

impl FfiDiagnosticsSinkAdapter {
    /// 使用宿主侧诊断日志接收端构造适配器实例。
    pub(crate) fn new(inner: Box<dyn FfiDiagnosticsSink>) -> Self {
        Self { inner }
    }
}

impl DiagnosticsSink for FfiDiagnosticsSinkAdapter {
    fn log(
        &self,
        category: &str,
        level: DiagnosticLevel,
        message: &str,
        fields: &[DiagnosticEntry],
    ) {
        let ffi_fields = fields.iter().cloned().map(Into::into).collect();

        self.inner.log(
            category.to_owned(),
            level.into(),
            message.to_owned(),
            ffi_fields,
        );
    }
}
