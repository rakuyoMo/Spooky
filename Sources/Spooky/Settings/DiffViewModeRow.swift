import SwiftUI

// MARK: - DiffViewModeRow

/// Text 页的 Diff 视图：单栏、两栏各一张示意图，点一张即切换，各窗口里的文本 Diff 随即换成这种视图。
struct DiffViewModeRow: View {
    /// 当前的视图；与 View › Diff View 读写同一个偏好。
    @AppStorage(DiffViewMode.preferenceKey)
    private var selection = DiffViewMode.unified

    /// 右对齐的标签与控件列里从左缘起的两张示意图。
    var body: some View {
        // 当前的视图在这里读出：行的内容是到 `SettingsRow` 的 `body` 里才执行的闭包，
        // 只在闭包里读的话，偏好在别处改到第二次起，示意图就不再跟着变
        let current = selection

        return SettingsRow(AppLocalization.text("text.diffView"), alignment: .center) {
            HStack(spacing: 6) {
                ForEach(DiffViewMode.allCases, id: \.self) { mode in
                    SettingsThumbnailOption(title: mode.title, isSelected: mode == current) {
                        selection = mode
                    } thumbnail: {
                        DiffViewSketch(mode: mode)
                            .accessibilityHidden(true)
                    }
                }
            }
        }
    }
}

// MARK: - DiffViewSketch

/// 自绘的 Diff 视图示意图：同一处改动在单栏与两栏里的样子，两栏的一张中间是一条分隔线。
///
/// 各部分都用系统的语义色，随 App 的外观变化，不跟随文本主题。
private struct DiffViewSketch: View {
    /// 单栏的各行：上下文行之间连着两行删除、三行新增。
    private static let unifiedLines: [DiffSketchLine] = [
        .context(34),
        .removed(46),
        .removed(28),
        .added(40),
        .added(52),
        .added(24),
        .context(34),
    ]

    /// 两栏里旧版一栏的各行：删除行比新增行少一行，少的一排是空白格。
    private static let oldLines: [DiffSketchLine] = [
        .context(17),
        .removed(23),
        .removed(14),
        .blank,
        .context(17),
        .context(11),
        .context(21),
    ]

    /// 两栏里新版一栏的各行：上下文行与旧版一栏相同。
    private static let newLines: [DiffSketchLine] = [
        .context(17),
        .added(20),
        .added(26),
        .added(12),
        .context(17),
        .context(11),
        .context(21),
    ]

    /// 要画的视图。
    let mode: DiffViewMode

    /// 单栏只有一栏，两栏是分隔线两侧的旧版与新版各一栏。
    var body: some View {
        HStack(spacing: 0) {
            switch mode {
            case .unified:
                DiffSketchColumn(lines: Self.unifiedLines)

            case .sideBySide:
                DiffSketchColumn(lines: Self.oldLines)

                Rectangle()
                    .fill(Color(nsColor: .separatorColor))
                    .frame(width: 1)

                DiffSketchColumn(lines: Self.newLines)
            }
        }
        .background(Color(nsColor: .textBackgroundColor))
    }
}

// MARK: - DiffSketchLine

/// 示意图里的一行；带的数值是文本区里代表文字的横条的宽度。
private enum DiffSketchLine {
    /// 上下文行。
    case context(CGFloat)

    /// 删除行：文本区是红色底。
    case removed(CGFloat)

    /// 新增行：文本区是绿色底。
    case added(CGFloat)

    /// 空白格：另一栏在这一排多出一行。
    case blank
}

// MARK: - DiffSketchColumn

/// 示意图里的一栏：左侧窄的行号栏与右侧的文本区，各行自上而下排列。
private struct DiffSketchColumn: View {
    /// 行号栏的宽度，不含右侧 1 pt 的边线。
    private static let gutterWidth: CGFloat = 9

    /// 这一栏的各行。
    let lines: [DiffSketchLine]

    /// 各行高 7 pt，上下各留 2 pt；行号栏的边线从顶画到底。
    var body: some View {
        VStack(spacing: 0) {
            ForEach(lines.indices, id: \.self) {
                row(lines[$0])
                    .frame(height: 7)
            }
        }
        .padding(.vertical, 2)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .overlay(alignment: .leading) {
            Rectangle()
                .fill(Color(nsColor: .separatorColor))
                .frame(width: 1)
                .padding(.leading, Self.gutterWidth)
        }
    }

    /// 一行：空白格整排铺一个与背景分得清的底色，其余的行是行号与文字，增删行的文本区带底色。
    @ViewBuilder
    private func row(_ line: DiffSketchLine) -> some View {
        switch line {
        case .context(let width):
            cells(textWidth: width, tint: .clear)

        case .removed(let width):
            cells(textWidth: width, tint: Color(nsColor: .systemRed).opacity(0.25))

        case .added(let width):
            cells(textWidth: width, tint: Color(nsColor: .systemGreen).opacity(0.25))

        case .blank:
            Color.primary.opacity(0.1)
        }
    }

    /// 行号栏里代表行号的短横与文本区里代表文字的横条，两者之间空出边线的位置。
    ///
    /// - Parameters:
    ///   - textWidth: 文字横条的宽度。
    ///   - tint: 文本区的底色。
    private func cells(textWidth: CGFloat, tint: Color) -> some View {
        HStack(spacing: 1) {
            Capsule()
                .fill(Color(nsColor: .tertiaryLabelColor))
                .frame(width: 5, height: 3)
                .frame(width: Self.gutterWidth)

            Capsule()
                .fill(Color(nsColor: .tertiaryLabelColor))
                .frame(width: textWidth, height: 3)
                .padding(.leading, 3)
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
                .background(tint)
        }
    }
}
