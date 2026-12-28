import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - PullRequestMarkdownView

/// 评论与描述的原生 Markdown 视图：基于 Rust 核心解析的 `MarkdownDocument` AST 按块级原生渲染。
///
/// 保持向后兼容，仅传 `text` 时按默认外观与无上下文模式解析；传入 `context`、`themes`、`imageClient`
/// 与 `onHeightChange` 后可支持平台链接补全、主题代码高亮、同源图片拉取与折叠/图片加载后的行高重算。
struct PullRequestMarkdownView: View {
    /// 外部接管 `<details>` 折叠块展开状态的读写回调。
    ///
    /// 由外层列表协调器统一持有并同时注入展示单元格与离屏测高宿主，确保行高同步且复用不串台。
    struct DetailsExpansion {
        /// 读取指定确定性路径当前的展开状态；无覆写记录时返回文档默认 `defaultOpen`。
        let isExpanded: (_ path: String, _ defaultOpen: Bool) -> Bool

        /// 切换指定确定性路径的展开状态并通知外层同步刷新单元格与行高。
        let toggle: (_ path: String, _ defaultOpen: Bool) -> Void

        /// 为同一行内多个独立 Markdown 区域拼接命名空间前缀，避免路径互相覆盖。
        func scoped(_ prefix: String) -> Self {
            // 统一将命名空间前缀与块路径以斜杠拼接，确保不同子区域隔离
            Self(
                isExpanded: { path, defaultOpen in
                    isExpanded("\(prefix)/\(path)", defaultOpen)
                },
                toggle: { path, defaultOpen in
                    toggle("\(prefix)/\(path)", defaultOpen)
                }
            )
        }
    }

    /// 正文的 Markdown 原文。
    let text: String

    /// 可选托管平台上下文，用于补全相对路径与 `#12` / `!12` / `@user` 等平台引用。
    var context: MarkdownContext? = nil

    /// 可选文本主题存储，用于代码块语法高亮与 `diff` / `patch` 增删底色。
    var themes: ThemeStore? = nil

    /// 可选托管服务客户端，供同主机私有图片加载参考。
    var imageClient: HostingClient? = nil

    /// 可选外部折叠块展开状态接管回调；为空时由折叠块内部自行维护本地展开状态。
    var detailsExpansion: DetailsExpansion? = nil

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
                    pathPrefix: "b",
                    detailsExpansion: detailsExpansion,
                    onHeightChange: onHeightChange
                )
            }

            if !document.footnotes.isEmpty {
                PullRequestMarkdownFootnotesView(
                    footnotes: document.footnotes,
                    themes: themes,
                    imageClient: imageClient,
                    detailsExpansion: detailsExpansion,
                    onHeightChange: onHeightChange
                )
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}
