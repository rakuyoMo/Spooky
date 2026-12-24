//! 语法识别、紧凑缓冲区着色与 Diff 双侧并行协调器的 UniFFI 导出层。

use std::sync::Arc;

use spooky_core::syntax::{
    DiffSyntaxHighlightRequest, PathLanguage, SyntaxHighlightCoordinator, SyntaxHighlightRequest,
    UNKNOWN_FILE_LIMIT, detect_language, interpreter_language, language_for_path, language_named,
    may_color_diff, path_language,
};

use crate::runtime::FfiCancelToken;

/// 路径语言识别结果的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum FfiPathLanguage {
    /// 已识别出目标语言规范名。
    Language {
        /// 语言规范名。
        name: String,
    },

    /// 明确对应纯文本。
    Plaintext,

    /// 无法通过文件名或扩展名识别。
    Unknown,
}

impl From<PathLanguage> for FfiPathLanguage {
    /// 将核心层路径语言枚举转换为 UniFFI 导出枚举。
    fn from(value: PathLanguage) -> Self {
        match value {
            PathLanguage::Language(name) => Self::Language { name },
            PathLanguage::Plaintext => Self::Plaintext,
            PathLanguage::Unknown => Self::Unknown,
        }
    }
}

/// 单文件语法着色请求的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiSyntaxHighlightRequest {
    /// 可选视图作用域标识，同作用域新请求会非阻塞抢占旧任务。
    pub scope: Option<String>,

    /// 调用方提供的快照指纹；为空时由核心层按内容计算摘要。
    pub fingerprint: Vec<u8>,

    /// 待着色的文本全文。
    pub text: String,

    /// 目标语言名或别名。
    pub language: String,

    /// 语法着色总开关。
    pub syntax_enabled: bool,

    /// 可选最大字节数上限。
    pub max_bytes: Option<u64>,
}

impl From<FfiSyntaxHighlightRequest> for SyntaxHighlightRequest {
    /// 将 FFI 单文件着色请求转换为核心层请求结构。
    fn from(req: FfiSyntaxHighlightRequest) -> Self {
        Self {
            scope: req.scope,
            fingerprint: req.fingerprint,
            text: req.text,
            language: req.language,
            syntax_enabled: req.syntax_enabled,
            max_bytes: req.max_bytes,
        }
    }
}

/// Diff 双侧全文语法着色请求的 FFI 表示。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffSyntaxHighlightRequest {
    /// 可选视图作用域标识，同作用域新请求会非阻塞抢占旧任务。
    pub scope: Option<String>,

    /// 调用方提供的快照指纹；为空时由核心层按双侧内容计算摘要。
    pub fingerprint: Vec<u8>,

    /// 旧版文件路径。
    pub old_path: String,

    /// 旧版文件全文。
    pub old_text: String,

    /// 新版文件路径。
    pub new_path: String,

    /// 新版文件全文。
    pub new_text: String,

    /// 语法着色总开关。
    pub syntax_enabled: bool,

    /// Diff 语法着色子开关。
    pub diff_syntax_enabled: bool,

    /// 可选单侧最大字节数上限。
    pub max_bytes: Option<u64>,
}

impl From<FfiDiffSyntaxHighlightRequest> for DiffSyntaxHighlightRequest {
    /// 将 FFI Diff 双侧着色请求转换为核心层请求结构。
    fn from(req: FfiDiffSyntaxHighlightRequest) -> Self {
        Self {
            scope: req.scope,
            fingerprint: req.fingerprint,
            old_path: req.old_path,
            old_text: req.old_text,
            new_path: req.new_path,
            new_text: req.new_text,
            syntax_enabled: req.syntax_enabled,
            diff_syntax_enabled: req.diff_syntax_enabled,
            max_bytes: req.max_bytes,
        }
    }
}

/// Diff 双侧全文语法着色结果，分别封装旧版与新版紧凑平面缓冲区。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiDiffSyntaxHighlightResult {
    /// 旧版紧凑平面缓冲区。
    pub old_spans_blob: Vec<u8>,

    /// 新版紧凑平面缓冲区。
    pub new_spans_blob: Vec<u8>,
}

/// 暴露给宿主层的跨平台语法着色协调器 FFI 对象。
#[derive(uniffi::Object)]
pub struct FfiSyntaxHighlightCoordinator {
    /// 底层跨平台无锁协调器实例。
    inner: Arc<SyntaxHighlightCoordinator>,
}

#[uniffi::export]
impl FfiSyntaxHighlightCoordinator {
    /// 创建初始化完成的语法着色协调器实例。
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(SyntaxHighlightCoordinator::new()),
        })
    }

    /// 返回未知扩展名按内容探测语言的最大字符上限。
    pub fn unknown_file_limit(&self) -> u64 {
        UNKNOWN_FILE_LIMIT as u64
    }

    /// 判断总开关与 Diff 子开关组合后是否启用语法着色。
    pub fn effective_enabled(
        &self,
        syntax_enabled: bool,
        is_diff: bool,
        diff_syntax_enabled: bool,
    ) -> bool {
        SyntaxHighlightCoordinator::effective_enabled(syntax_enabled, is_diff, diff_syntax_enabled)
    }

    /// 不区分大小写地查找规范语言名。
    pub fn language_named(&self, name: String) -> Option<String> {
        language_named(&name)
    }

    /// 从首行 `#!` 解释器探测规范语言名。
    pub fn interpreter_language(&self, content: String) -> Option<String> {
        interpreter_language(&content)
    }

    /// 按路径与可选文本内容识别路径语言分类。
    pub fn path_language(&self, path: String, content: Option<String>) -> FfiPathLanguage {
        path_language(&path, content.as_deref()).into()
    }

    /// 综合路径与可选内容识别文件语言；纯文本或未知返回 `None`。
    pub fn language_for_path(&self, path: String, content: Option<String>) -> Option<String> {
        language_for_path(&path, content.as_deref())
    }

    /// 按文本内容自动探测语言；无明显语法特征时返回 `None`。
    pub fn detect_language(&self, content: String) -> Option<String> {
        detect_language(&content)
    }

    /// 判断给定 Diff 的两侧路径是否值得进行语法着色。
    pub fn may_color_diff(&self, is_binary: bool, old_path: String, new_path: String) -> bool {
        may_color_diff(is_binary, &old_path, &new_path)
    }

    /// 异步执行单文件语法着色，返回紧凑平面缓冲区（空表示禁用、取消或纯文本）。
    pub async fn highlight(
        &self,
        request: FfiSyntaxHighlightRequest,
        cancel: Arc<FfiCancelToken>,
    ) -> Vec<u8> {
        let coordinator = Arc::clone(&self.inner);
        let core_request = SyntaxHighlightRequest::from(request);
        let core_cancel = cancel.inner();

        spooky_core::runtime::spawn(async move {
            let blob = coordinator
                .highlight_encoded(core_request, core_cancel)
                .await;

            Arc::unwrap_or_clone(blob)
        })
        .await
        .unwrap_or_default()
    }

    /// 异步执行 Diff 双侧全文并行语法着色，两侧均不可着色或已取消时返回 `None`。
    pub async fn highlight_diff(
        &self,
        request: FfiDiffSyntaxHighlightRequest,
        cancel: Arc<FfiCancelToken>,
    ) -> Option<FfiDiffSyntaxHighlightResult> {
        let coordinator = Arc::clone(&self.inner);
        let core_request = DiffSyntaxHighlightRequest::from(request);
        let core_cancel = cancel.inner();

        spooky_core::runtime::spawn(async move {
            let result = coordinator
                .highlight_diff_encoded(core_request, core_cancel)
                .await?;

            Some(FfiDiffSyntaxHighlightResult {
                old_spans_blob: Arc::unwrap_or_clone(result.old_blob),
                new_spans_blob: Arc::unwrap_or_clone(result.new_blob),
            })
        })
        .await
        .ok()
        .flatten()
    }
}

impl Default for FfiSyntaxHighlightCoordinator {
    /// 创建默认初始化的 FFI 语法着色协调器实例。
    fn default() -> Self {
        Self {
            inner: Arc::new(SyntaxHighlightCoordinator::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use spooky_core::runtime::runtime;
    use spooky_core::syntax::{SyntaxStyle, decode_syntax_lines};

    use super::*;

    #[test]
    fn ffi_syntax_coordinator_highlights_and_respects_cancel() {
        let coordinator = FfiSyntaxHighlightCoordinator::new();

        assert_eq!(coordinator.unknown_file_limit(), 20_000);
        assert!(coordinator.effective_enabled(true, false, false));
        assert!(!coordinator.effective_enabled(true, true, false));

        assert_eq!(
            coordinator.language_named("swift".to_owned()).as_deref(),
            Some("Swift")
        );

        assert_eq!(
            coordinator.path_language("notes.txt".to_owned(), None),
            FfiPathLanguage::Plaintext
        );

        assert!(!coordinator.may_color_diff(
            false,
            "notes.txt".to_owned(),
            "readme.txt".to_owned()
        ));
        assert!(coordinator.may_color_diff(false, "notes.txt".to_owned(), "build.h".to_owned()));

        runtime().block_on(async {
            let cancel = FfiCancelToken::new();
            let blob = coordinator
                .highlight(
                    FfiSyntaxHighlightRequest {
                        scope: Some("file-view".to_owned()),
                        fingerprint: Vec::new(),
                        text: "let x = 1".to_owned(),
                        language: "swift".to_owned(),
                        syntax_enabled: true,
                        max_bytes: None,
                    },
                    Arc::clone(&cancel),
                )
                .await;

            let lines = decode_syntax_lines(&blob).expect("valid buffer");
            assert_eq!(lines.len(), 1);
            assert_eq!(
                lines[0].first().and_then(|s| s.style),
                Some(SyntaxStyle::Keyword)
            );

            // 预取消令牌应当立即返回空缓冲区
            cancel.cancel();

            let cancelled_blob = coordinator
                .highlight(
                    FfiSyntaxHighlightRequest {
                        scope: Some("file-view".to_owned()),
                        fingerprint: vec![1, 2, 3],
                        text: "let y = 2".to_owned(),
                        language: "swift".to_owned(),
                        syntax_enabled: true,
                        max_bytes: None,
                    },
                    cancel,
                )
                .await;

            assert!(cancelled_blob.is_empty());

            let diff_cancel = FfiCancelToken::new();
            let diff = coordinator
                .highlight_diff(
                    FfiDiffSyntaxHighlightRequest {
                        scope: Some("diff-view".to_owned()),
                        fingerprint: Vec::new(),
                        old_path: "a.h".to_owned(),
                        old_text: "@class X;".to_owned(),
                        new_path: "a.h".to_owned(),
                        new_text: "namespace a {}".to_owned(),
                        syntax_enabled: true,
                        diff_syntax_enabled: true,
                        max_bytes: None,
                    },
                    diff_cancel,
                )
                .await
                .expect("diff highlight should succeed");

            let new_lines = decode_syntax_lines(&diff.new_spans_blob).expect("valid new buffer");
            assert_eq!(
                new_lines[0].first().and_then(|s| s.style),
                Some(SyntaxStyle::Keyword)
            );
        });
    }
}
