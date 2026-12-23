import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - PullRequestMarkdownView

/// 评论与描述的原生 Markdown 视图：基于 Rust 核心解析的 `MarkdownDocument` AST 按块级原生渲染。
///
/// 保持向后兼容，仅传 `text` 时按默认外观与无上下文模式解析；传入 `context`、`themes`、`imageClient`
/// 与 `onHeightChange` 后可支持平台链接补全、主题代码高亮、同源图片拉取与折叠/图片加载后的行高重算。
struct PullRequestMarkdownView: View {
    /// 正文的 Markdown 原文。
    let text: String

    /// 可选托管平台上下文，用于补全相对路径与 `#12` / `!12` / `@user` 等平台引用。
    var context: MarkdownContext? = nil

    /// 可选文本主题存储，用于代码块语法高亮与 `diff` / `patch` 增删底色。
    var themes: ThemeStore? = nil

    /// 可选托管服务客户端，供同主机私有图片加载参考。
    var imageClient: HostingClient? = nil

    /// 折叠切换或图片加载完成后需要外层重算行高时的回调。
    var onHeightChange: (() -> Void)? = nil

    /// 按块级 AST 纵向排布正文内容与文末脚注区。
    var body: some View {
        let document = PullRequestMarkdown.document(for: text, context: context)

        VStack(alignment: .leading, spacing: 10) {
            if !document.blocks.isEmpty {
                PullRequestMarkdownBlockList(
                    blocks: document.blocks,
                    themes: themes,
                    imageClient: imageClient,
                    spacing: 10,
                    onHeightChange: onHeightChange
                )
            }

            if !document.footnotes.isEmpty {
                PullRequestMarkdownFootnotesView(
                    footnotes: document.footnotes,
                    themes: themes,
                    imageClient: imageClient,
                    onHeightChange: onHeightChange
                )
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}
