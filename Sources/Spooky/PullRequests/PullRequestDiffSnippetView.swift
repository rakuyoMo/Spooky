import SpookyDomain
import SpookyMacAdapters
import SpookyServices
import SwiftUI

// MARK: - PullRequestDiffSnippetView

/// 代码评审线程卡片中的紧凑 Diff 代码预览区，按主题与文件语言高亮代码并标出被评论的行。
struct PullRequestDiffSnippetView: View {
    /// 目标代码位置与 `diffHunk` 原文。
    let location: PullRequestCodeLocation

    /// 当前仓库窗口的主题管理，可选。
    var themes: ThemeStore? = nil

    /// 当前外观模式。
    @Environment(\.colorScheme)
    private var colorScheme

    /// 一个制表符展开的空格数。
    @AppStorage(TextPreferences.tabWidthKey)
    private var tabWidth = TextPreferences.defaultTabWidth

    /// 是否显示不可见字符。
    @AppStorage(TextPreferences.showsInvisiblesKey)
    private var showsInvisibles = false

    /// 语法着色总开关。
    @AppStorage(TextPreferences.syntaxColoringKey)
    private var colorsSyntax = true

    /// Diff 语法着色开关。
    @AppStorage(TextPreferences.diffSyntaxColoringKey)
    private var colorsDiffSyntax = true

    /// 异步计算得到的逐行语法着色片段。
    @State
    private var highlightedLines: [[SyntaxSpan]] = []

    /// 空 `diffHunk` 或无法解析出代码行时不占高度；其余渲染紧凑等宽代码行。
    var body: some View {
        let rows = SnippetParser.parse(location: location)

        if !rows.isEmpty {
            let style = TextStyle(
                theme: TextTheme.current(dark: colorScheme == .dark, in: themes),
                tabWidth: tabWidth,
                showsInvisibles: showsInvisibles
            )

            VStack(alignment: .leading, spacing: 0) {
                ForEach(Array(rows.enumerated()), id: \.element.id) { index, row in
                    let spans = highlightedLines.indices.contains(index) ? highlightedLines[index] : nil

                    SnippetLineRow(row: row, spans: spans, style: style)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(style.color("background"))
            .task(id: HighlightKey(path: location.path, hunk: location.diffHunk, enabled: colorsSyntax && colorsDiffSyntax)) {
                await loadHighlights(for: rows)
            }
        }
    }

    /// 识别语言并按行生成语法高亮片段；未启用着色或识别失败时清空片段回退纯文本。
    private func loadHighlights(for rows: [SnippetRow]) async {
        let enabled = SyntaxHighlighter.effectiveEnabled(
            syntaxEnabled: colorsSyntax,
            isDiff: true,
            diffSyntaxEnabled: colorsDiffSyntax
        )

        guard enabled else {
            highlightedLines = []
            return
        }

        let sourceText = rows.map(\.code).joined(separator: "\n")

        guard let language = SyntaxHighlighter.language(forPath: location.path, content: sourceText) else {
            highlightedLines = []
            return
        }

        let spans = await SyntaxHighlighter.highlight(
            sourceText,
            as: language,
            syntaxEnabled: enabled
        )

        guard !Task.isCancelled else {
            return
        }

        highlightedLines = spans
    }
}

// MARK: - Supporting Views & Models

extension PullRequestDiffSnippetView {
    /// 触发重新着色的身份键。
    private struct HighlightKey: Equatable {
        /// 代码所在路径，用于推断语言。
        let path: String

        /// 片段原文。
        let hunk: String

        /// 语法着色是否启用。
        let enabled: Bool
    }

    /// 单行 Diff 代码的排版行：左侧 3 pt 命中边条、旧新双行号、前缀符号与代码正文。
    private struct SnippetLineRow: View {
        /// 解析后的一行数据。
        let row: SnippetRow

        /// 这一行的语法高亮片段。
        let spans: [SyntaxSpan]?

        /// 文本区样式。
        let style: TextStyle

        /// 增行、删行与上下文各自对应的底色。
        private var rowBackground: Color {
            switch row.kind {
            case .added: themeLineColor("added")
            case .deleted: themeLineColor("deleted")
            case .context: .clear
            }
        }

        /// 行高随字体自适应，选中范围与背景按行类型着色。
        var body: some View {
            HStack(alignment: .firstTextBaseline, spacing: 0) {
                lineNumber(row.oldNumber)

                lineNumber(row.newNumber)

                Text(row.kind.symbol)
                    .font(style.font)
                    .foregroundStyle(style.lineNumberColor)
                    .frame(width: 14, alignment: .center)

                Text(TextLineRenderer.attributed(row.code, spans: spans, style: style))
                    .font(style.font)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.trailing, 8)
            }
            .padding(.leading, 3)
            .padding(.vertical, 1)
            .background(rowBackground)
            .overlay(alignment: .leading) {
                Rectangle()
                    .fill(row.isTarget ? Color.accentColor : .clear)
                    .frame(width: 3)
            }
            .fixedSize(horizontal: false, vertical: true)
        }

        /// 单侧行号文本，定宽右对齐。
        private func lineNumber(_ number: Int?) -> some View {
            Text(number.map(String.init) ?? "")
                .font(.system(size: max(10, style.theme.fontSize - 1), design: .monospaced))
                .foregroundStyle(style.lineNumberColor)
                .frame(width: 36, alignment: .trailing)
                .padding(.trailing, 4)
        }

        /// 从主题读取行底色，缺失时使用命名色回退。
        private func themeLineColor(_ key: String) -> Color {
            if let color = style.theme.colors[key] {
                return color.calibratedColor
            }

            return TextTheme.namedColorFallbacks[key].map(AppPalette.color) ?? .clear
        }
    }

    /// 解析出的一行 Diff 记录。
    struct SnippetRow: Identifiable {
        /// 行类型：新增、删除或上下文。
        enum Kind {
            case added
            case deleted
            case context

            /// 显示在行首的前缀符号。
            var symbol: String {
                switch self {
                case .added: "+"
                case .deleted: "-"
                case .context: " "
                }
            }
        }

        /// 片段内的序号。
        let id: Int

        /// 行类型。
        let kind: Kind

        /// 旧版本行号；新增行为 nil。
        let oldNumber: Int?

        /// 新版本行号；删除行为 nil。
        let newNumber: Int?

        /// 去掉 `+` / `-` / ` ` 前缀后的代码文本。
        let code: String

        /// 是否命中评论的目标行范围。
        let isTarget: Bool
    }
}

// MARK: PullRequestDiffSnippetView.SnippetParser

extension PullRequestDiffSnippetView {
    /// 委托 Rust ``HeadlessPullRequestConversationEngine.parseDiffSnippet`` 解析 `diffHunk` 并围绕目标行裁剪上下文。
    enum SnippetParser {
        /// 解析 `diffHunk` 中的行号与增删标记，过长时围绕被评论行裁剪。
        static func parse(location: PullRequestCodeLocation) -> [SnippetRow] {
            HeadlessPullRequestConversationEngine.parseDiffSnippet(location: location)
                .map { row in
                    let kind: SnippetRow.Kind =
                        switch row.kind {
                        case .added: .added
                        case .deleted: .deleted
                        case .context: .context
                        }

                    return SnippetRow(
                        id: row.id,
                        kind: kind,
                        oldNumber: row.oldNumber,
                        newNumber: row.newNumber,
                        code: row.code,
                        isTarget: row.isTarget
                    )
                }
        }
    }
}
