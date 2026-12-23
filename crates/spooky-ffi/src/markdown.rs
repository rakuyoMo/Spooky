//! GitHub / GitLab Flavored Markdown 解析服务的 UniFFI 导出层。

use spooky_core::markdown::{MarkdownContext, parse_markdown_json};

/// Markdown 解析上下文的 FFI 表示，用于平台感知自动链接与相对资源路径补全。
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FfiMarkdownContext {
    /// 托管服务类型：`"github"` 或 `"gitlab"`；无上下文时可为 `None`。
    pub service: Option<String>,

    /// 实例网页根地址，如 `"https://github.com"` 或 `"https://gitlab.example.com"`。
    pub base_url: Option<String>,

    /// 目标项目路径，如 `"owner/repo"` 或 `"group/subgroup/project"`。
    pub project: Option<String>,
}

impl From<FfiMarkdownContext> for MarkdownContext {
    fn from(ctx: FfiMarkdownContext) -> Self {
        Self {
            service: ctx.service,
            base_url: ctx.base_url,
            project: ctx.project,
        }
    }
}

/// 解析 Markdown 文本并输出 camelCase JSON 字符串，供宿主端解码为强类型 AST。
#[uniffi::export]
pub fn markdown_parse_json(text: String, context: Option<FfiMarkdownContext>) -> String {
    let core_context = context.map(MarkdownContext::from);

    parse_markdown_json(&text, core_context.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffi_markdown_parse_json_exports_valid_camel_case_ast() {
        let ctx = FfiMarkdownContext {
            service: Some("github".to_owned()),
            base_url: Some("https://github.com".to_owned()),
            project: Some("owner/repo".to_owned()),
        };

        let json = markdown_parse_json("# Title\n\nSee #12 and :rocket:".to_owned(), Some(ctx));

        assert!(json.contains("\"type\":\"heading\""));
        assert!(json.contains("\"id\":\"title\""));
        assert!(json.contains("\"type\":\"paragraph\""));
        assert!(json.contains("https://github.com/owner/repo/issues/12"));
        assert!(json.contains("🚀"));

        let empty_json = markdown_parse_json(String::new(), None);

        assert_eq!(empty_json, "{\"blocks\":[],\"footnotes\":[]}");
    }
}
