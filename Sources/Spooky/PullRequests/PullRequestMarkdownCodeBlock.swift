import AppKit
import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - PullRequestMarkdownCodeBlockView

/// 原生代码块视图：顶部 26 pt 语言与复制工具条，正文按当前 `TextTheme` 异步语法高亮并支持 `diff` / `patch` 增删底色。
struct PullRequestMarkdownCodeBlockView: View {
    /// 可选语言标识（如 `swift`、`rust`、`diff`）。
    let language: String?

    /// 代码块原始文本。
    let code: String

    /// 应用主题存储；为空时按当前外观回退到内置默认主题。
    var themes: ThemeStore? = nil

    /// 当前系统外观。
    @Environment(\.colorScheme)
    private var colorScheme

    /// 异步计算得到的逐行语法着色片段。
    @State
    private var spans: [[SyntaxSpan]] = []

    /// 复制按钮的短暂已复制提示状态。
    @State
    private var copied = false

    /// 重置已复制提示状态的延时任务。
    @State
    private var copyTask: Task<Void, Never>? = nil

    /// 顶部紧凑工具条与横向可滚动代码区域。
    var body: some View {
        let theme = TextTheme.current(dark: colorScheme == .dark, in: themes)
        let style = TextStyle(theme: theme, tabWidth: 4, showsInvisibles: false)
        let normalizedCode = Self.normalizedCode(code)
        let lines = Self.codeLines(from: normalizedCode)
        let isDiff = Self.isDiffLanguage(language)

        VStack(alignment: .leading, spacing: 0) {
            headerBar

            Rectangle()
                .fill(AppPalette.color("general_border_color").opacity(0.6))
                .frame(height: 1)

            ScrollView(.horizontal) {
                VStack(alignment: .leading, spacing: 0) {
                    ForEach(lines.indices, id: \.self) { index in
                        let line = lines[index]
                        let lineSpans = index < spans.count ? spans[index] : nil
                        let attributed = TextLineRenderer.attributed(line, spans: lineSpans, style: style)

                        Text(attributed)
                            .font(style.font)
                            .foregroundStyle(style.textColor)
                            .frame(
                                maxWidth: .infinity,
                                minHeight: ceil(theme.fontSize * 1.35),
                                alignment: .leading
                            )
                            .padding(.horizontal, 10)
                            .padding(.vertical, 1)
                            .background(Self.diffBackground(for: line, isDiff: isDiff, theme: theme))
                    }
                }
                .padding(.vertical, 8)
                .textSelection(.enabled)
            }
            .background(
                theme.colors["background"]?.calibratedColor
                    ?? AppPalette.color("repository_pullrequests_code_block_background_color")
            )
        }
        .clipShape(RoundedRectangle(cornerRadius: 6))
        .overlay {
            RoundedRectangle(cornerRadius: 6)
                .strokeBorder(AppPalette.color("general_border_color"), lineWidth: 1)
        }
        .task(id: HighlightKey(language: language, code: normalizedCode)) {
            await loadHighlights(code: normalizedCode)
        }
        .onDisappear {
            copyTask?.cancel()
            copyTask = nil
        }
    }
}

// MARK: - PullRequestMarkdownCodeBlockView + Private

extension PullRequestMarkdownCodeBlockView {
    /// 触发异步语法高亮重算的组合键。
    private struct HighlightKey: Equatable {
        /// 代码块语言标识。
        let language: String?

        /// 规范化后的代码正文。
        let code: String
    }

    /// 26 pt 高的顶部工具条：左侧显示语言，右侧提供一键复制按钮。
    private var headerBar: some View {
        HStack(spacing: 8) {
            if let label = Self.trimmedLanguage(language) {
                Text(label)
                    .font(.system(size: 11, weight: .medium, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }

            Spacer(minLength: 8)

            Button {
                copyCode()
            } label: {
                Label(
                    AppLocalization.text(copied ? "pullRequests.markdown.copied" : "pullRequests.markdown.copyCode"),
                    systemImage: copied ? "checkmark" : "doc.on.doc"
                )
                .font(.system(size: 11))
                .foregroundStyle(copied ? Color.accentColor : Color.secondary)
            }
            .buttonStyle(.borderless)
        }
        .padding(.horizontal, 10)
        .frame(height: 26)
        .background(AppPalette.color("repository_pullrequests_code_block_background_color"))
    }

    /// 去掉代码块末尾多余的一个换行符。
    private static func normalizedCode(_ raw: String) -> String {
        raw.hasSuffix("\n") ? String(raw.dropLast()) : raw
    }

    /// 按换行符拆分代码行，保留空行。
    private static func codeLines(from normalized: String) -> [String] {
        normalized.split(separator: "\n", omittingEmptySubsequences: false).map(String.init)
    }

    /// 修剪空白后的语言名；为空时返回 nil。
    private static func trimmedLanguage(_ raw: String?) -> String? {
        guard let trimmed = raw?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmed.isEmpty else {
            return nil
        }

        return trimmed
    }

    /// 判断是否为 `diff` 或 `patch` 语言。
    static func isDiffLanguage(_ raw: String?) -> Bool {
        guard let normalized = trimmedLanguage(raw)?.lowercased() else {
            return false
        }

        return normalized == "diff" || normalized == "patch"
    }

    /// 为 `diff` / `patch` 代码块按行首标记提供主题增删或 hunk 底色。
    static func diffBackground(for line: String, isDiff: Bool, theme: TextTheme) -> Color {
        guard isDiff else {
            return .clear
        }

        if line.hasPrefix("+"), !line.hasPrefix("+++") {
            return theme.colors["added"]?.calibratedColor ?? Color.green.opacity(0.18)
        }

        if line.hasPrefix("-"), !line.hasPrefix("---") {
            return theme.colors["deleted"]?.calibratedColor ?? Color.red.opacity(0.18)
        }

        if line.hasPrefix("@@") {
            return theme.colors["modified"]?.calibratedColor.opacity(0.5)
                ?? AppPalette.color("general_info_background_color")
        }

        return .clear
    }

    /// 按语言名或伪路径扩展名解析规范语言并计算逐行语法着色片段；语言未知或内容为空时返回空数组。
    static func highlightedSpans(for code: String, language: String?) async -> [[SyntaxSpan]] {
        guard let raw = trimmedLanguage(language), !code.isEmpty else {
            return []
        }

        let resolved: String? =
            if let direct = SyntaxHighlighter.language(named: raw) {
                direct
            } else {
                SyntaxHighlighter.language(forPath: "code.\(raw)", content: nil)
            }

        guard !Task.isCancelled, let resolved else {
            return []
        }

        return await SyntaxHighlighter.highlight(code, as: resolved)
    }

    /// 将代码写入系统剪贴板并展示短暂的已复制状态。
    private func copyCode() {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(Self.normalizedCode(code), forType: .string)

        copied = true
        copyTask?.cancel()
        copyTask = Task {
            try? await Task.sleep(for: .seconds(1.5))

            guard !Task.isCancelled else { return }

            copied = false
        }
    }

    /// 异步加载代码块的逐行语法着色片段，并在任务未取消时更新视图状态。
    private func loadHighlights(code: String) async {
        let highlighted = await Self.highlightedSpans(for: code, language: language)

        guard !Task.isCancelled else {
            return
        }

        spans = highlighted
    }
}

// MARK: - PullRequestMarkdownMathBlockView

/// 块级数学公式卡片：居中展示衬线斜体美化公式，右上角提供复制原始 LaTeX 按钮。
struct PullRequestMarkdownMathBlockView: View {
    /// 原始 LaTeX 字符串。
    let latex: String

    /// Rust 端美化后的 Unicode 数学表达式。
    let rendered: String

    /// 复制按钮的短暂已复制提示状态。
    @State
    private var copied = false

    /// 重置已复制提示状态的延时任务。
    @State
    private var copyTask: Task<Void, Never>? = nil

    /// 圆角公式卡片主体。
    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Spacer(minLength: 8)

                Button {
                    copyLatex()
                } label: {
                    Label(
                        AppLocalization.text(copied ? "pullRequests.markdown.copied" : "pullRequests.markdown.copyCode"),
                        systemImage: copied ? "checkmark" : "doc.on.doc"
                    )
                    .font(.system(size: 11))
                    .foregroundStyle(copied ? Color.accentColor : Color.secondary)
                }
                .buttonStyle(.borderless)
            }

            ScrollView(.horizontal) {
                Text(rendered)
                    .font(.system(size: 15, design: .serif))
                    .italic()
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .center)
                    .padding(.vertical, 4)
            }
        }
        .padding(10)
        .background(AppPalette.color("repository_pullrequests_code_block_background_color").opacity(0.6))
        .clipShape(RoundedRectangle(cornerRadius: 6))
        .overlay {
            RoundedRectangle(cornerRadius: 6)
                .strokeBorder(AppPalette.color("general_border_color"), lineWidth: 1)
        }
        .onDisappear {
            copyTask?.cancel()
            copyTask = nil
        }
    }

    /// 把原始 LaTeX 写入剪贴板并展示短暂的已复制提示。
    private func copyLatex() {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(latex, forType: .string)

        copied = true
        copyTask?.cancel()
        copyTask = Task {
            try? await Task.sleep(for: .seconds(1.5))

            guard !Task.isCancelled else { return }

            copied = false
        }
    }
}
