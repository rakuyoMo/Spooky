import SpookyDomain
import SpookyMacAdapters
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
                Rectangle()
                    .fill(row.isTarget ? Color.accentColor : .clear)
                    .frame(width: 3)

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
            .padding(.vertical, 1)
            .background(rowBackground)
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
    /// 解析统一格式的 `diffHunk` 字符串并截取目标行附近的上下文。
    enum SnippetParser {
        /// 片段过长时最多保留的行数。
        private static let maxVisibleLines = 14

        /// 围绕目标行上下保留的上下文行数。
        private static let contextPadding = 4

        /// 解析 `diffHunk` 中的行号与增删标记，过长时围绕被评论行裁剪。
        static func parse(location: PullRequestCodeLocation) -> [SnippetRow] {
            let trimmed = location.diffHunk.trimmingCharacters(in: .newlines)

            guard !trimmed.isEmpty else {
                return []
            }

            let rawLines = trimmed.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline)
                .map { line -> String in
                    line.hasSuffix("\r") ? String(line.dropLast()) : String(line)
                }

            var oldLine = 1
            var newLine = 1
            var parsed: [SnippetRow] = []

            for raw in rawLines {
                if let starts = parseHunkHeader(raw) {
                    oldLine = starts.oldStart
                    newLine = starts.newStart
                    continue
                }

                if raw.hasPrefix("\\") {
                    continue
                }

                let row = buildRow(raw, id: parsed.count, oldLine: &oldLine, newLine: &newLine, location: location)
                parsed.append(row)
            }

            return trimAroundTargets(parsed)
        }

        /// 解析单行内容并推进对应侧的行号。
        private static func buildRow(
            _ raw: String,
            id: Int,
            oldLine: inout Int,
            newLine: inout Int,
            location: PullRequestCodeLocation
        ) -> SnippetRow {
            let kind: SnippetRow.Kind
            let code: String
            let oldNumber: Int?
            let newNumber: Int?

            if raw.hasPrefix("+") {
                kind = .added
                code = String(raw.dropFirst())
                oldNumber = nil
                newNumber = newLine
                newLine += 1
            } else if raw.hasPrefix("-") {
                kind = .deleted
                code = String(raw.dropFirst())
                oldNumber = oldLine
                newNumber = nil
                oldLine += 1
            } else {
                kind = .context
                code = raw.hasPrefix(" ") ? String(raw.dropFirst()) : raw
                oldNumber = oldLine
                newNumber = newLine
                oldLine += 1
                newLine += 1
            }

            let target = isTargetRow(oldNumber: oldNumber, newNumber: newNumber, location: location)

            return SnippetRow(
                id: id,
                kind: kind,
                oldNumber: oldNumber,
                newNumber: newNumber,
                code: code,
                isTarget: target
            )
        }

        /// 解析 `@@ -oldStart[,oldCount] +newStart[,newCount] @@` 中的起始行号。
        private static func parseHunkHeader(_ line: String) -> (oldStart: Int, newStart: Int)? {
            guard line.hasPrefix("@@") else {
                return nil
            }

            guard let match = line.firstMatch(of: /^@@ -(\d+)(?:,\d+)? \+(\d+)(?:,\d+)? @@/) else {
                return nil
            }

            guard let oldStart = Int(match.output.1), let newStart = Int(match.output.2) else {
                return nil
            }

            return (oldStart, newStart)
        }

        /// 判断该行是否处于评论指定的单行或多行范围内。
        private static func isTargetRow(
            oldNumber: Int?,
            newNumber: Int?,
            location: PullRequestCodeLocation
        ) -> Bool {
            guard !location.isFileLevel, let end = location.endLine else {
                return false
            }

            let start = location.startLine ?? end
            let startSide = location.startSide ?? location.side

            if startSide == location.side {
                let number = location.side == .left ? oldNumber : newNumber
                return number.map { $0 >= min(start, end) && $0 <= max(start, end) } ?? false
            }

            // 跨侧多行评论时按各自侧别的起止条件判断命中
            if let oldNumber, startSide == .left, oldNumber >= start {
                return newNumber.map { $0 <= end } ?? true
            }

            if let newNumber, location.side == .right, newNumber <= end {
                return oldNumber.map { $0 >= start } ?? true
            }

            return false
        }

        /// 当 Diff 片段较长时，仅保留目标行前后各 `contextPadding` 行上下文或末尾片段。
        private static func trimAroundTargets(_ rows: [SnippetRow]) -> [SnippetRow] {
            guard rows.count > maxVisibleLines else {
                return rows
            }

            let targetIndices = rows.indices.filter { rows[$0].isTarget }

            guard let first = targetIndices.first, let last = targetIndices.last else {
                return Array(rows.suffix(maxVisibleLines))
            }

            let lower = max(0, first - contextPadding)
            let upper = min(rows.count - 1, last + contextPadding)
            return Array(rows[lower ... upper])
        }
    }
}
