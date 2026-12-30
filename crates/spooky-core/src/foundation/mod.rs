//! 跨平台基础设施模块，提供加密哈希、随机数、raw deflate 解压与结构化诊断日志。

use std::fmt;

pub mod compression;
pub mod crypto;
pub mod diagnostics;
pub mod redactor;
pub mod secret;

pub use compression::RawDeflateInflater;
pub use crypto::{random_bytes, sha256, sha256_chunks, sha256_hex};
pub use diagnostics::{
    DiagnosticEntry, DiagnosticField, DiagnosticLevel, DiagnosticsSink, SpookyTracingSubscriber,
    emit_diagnostic, install_diagnostics_sink,
};
pub use redactor::redact_diagnostic;
pub use secret::{SecretBytes, zeroize_bytes};

/// 基础设施操作失败时的统一错误类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FoundationError {
    /// 系统安全随机源生成字节失败。
    RandomGenerationFailed,

    /// raw deflate 流格式错误、遇到意外结束块或解压无进展。
    DecompressionFailed,
}

impl fmt::Display for FoundationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::RandomGenerationFailed => "random generation failed",
            Self::DecompressionFailed => "decompression failed",
        };

        formatter.write_str(message)
    }
}

impl std::error::Error for FoundationError {}
