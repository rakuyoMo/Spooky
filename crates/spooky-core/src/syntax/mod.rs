//! 跨平台高性能语法识别、并行着色引擎与协调调度模块。

mod aliases;
pub mod buffer;
mod cache;
pub mod coordinator;
mod detect;
pub mod engine;
pub mod git_blobs;
pub mod languages;
mod parallel;
mod scope_rules;
mod scopes;
pub mod style;

#[cfg(test)]
mod tests_coordinator;
#[cfg(test)]
mod tests_engine;
#[cfg(test)]
mod tests_languages;
#[cfg(test)]
mod tests_style_buffer;

pub use buffer::{decode_syntax_lines, encode_syntax_lines};
pub use coordinator::{
    DiffSyntaxHighlightRequest, EncodedDiffHighlight, SyntaxHighlightCoordinator,
    SyntaxHighlightRequest,
};
pub use engine::{MAX_LINE_BYTES, highlight_lines};
pub use git_blobs::{DiffBlobsHighlightError, GitDiffBlobsRequest};
pub use languages::{
    PLAINTEXT_LANGUAGE, PathLanguage, UNKNOWN_FILE_LIMIT, detect_language, interpreter_language,
    language_for_path, language_named, may_color_diff, path_language,
};
pub use style::{SyntaxSpan, SyntaxStyle, classify_scope_stack};
