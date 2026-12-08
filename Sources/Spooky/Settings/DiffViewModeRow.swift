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

/// 自绘的 Diff 视图示意图：同一类改动在单栏与两栏里的样子。
///
/// 两栏的一张照两栏视图画：旧版一栏在左、新版一栏在右，各自连续排版，较短的一栏下面留空；
/// 两栏的行号栏都贴着中间 6 pt 宽的中缝，旧版一栏左右镜像。
/// 修改组两栏都铺蓝色；纯新增组只在新版一栏铺绿色，旧版一栏在对应的行界画一条同色的细线。
/// 中缝里每个改动组一条同色、没有边线的 S 形色带，连起两栏的这一组，在细线一端收成细线。
///
/// 各部分都用系统的语义色，随 App 的外观变化，不跟随文本主题。
private struct DiffViewSketch: View {
    /// 单栏的各行：上下文行之间连着两行删除、三行新增。
    private static let unifiedLines: [DiffSketchLine] = [
        .context(34),
        .changed(46, .removed),
        .changed(28, .removed),
        .changed(40, .added),
        .changed(52, .added),
        .changed(24, .added),
        .context(34),
    ]

    /// 两栏里旧版一栏的各行：第 2、3 行是修改行，其余是上下文行；比新版一栏少两行，下面留空。
    private static let oldLines: [DiffSketchLine] = [
        .context(17),
        .changed(23, .modified),
        .changed(14, .modified),
        .context(17),
        .context(11),
    ]

    /// 两栏里新版一栏的各行：第 2–4 行是旧版的两行修改行改成的三行；第 5、7 行两行上下文行之间新增了第 6 行。
    private static let newLines: [DiffSketchLine] = [
        .context(17),
        .changed(20, .modified),
        .changed(24, .modified),
        .changed(12, .modified),
        .context(17),
        .changed(15, .added),
        .context(11),
    ]

    /// 两栏的改动组，范围按两栏各行的数组下标：修改组是旧版第 2–3 行与新版第 2–4 行；
    /// 纯新增组是新版第 6 行，在旧版一栏落在第 4、5 行之间的行界上。
    private static let groups: [DiffSketchGroup] = [
        DiffSketchGroup(old: 1 ..< 3, new: 1 ..< 4, change: .modified),
        DiffSketchGroup(old: 4 ..< 4, new: 5 ..< 6, change: .added),
    ]

    /// 两栏之间中缝的宽度。
    private static let seamWidth: CGFloat = 6

    /// 要画的视图。
    let mode: DiffViewMode

    /// 单栏只有一栏；两栏是中缝两侧的旧版与新版各一栏，旧版一栏盖着细线，中缝里是色带。
    var body: some View {
        HStack(spacing: 0) {
            switch mode {
            case .unified:
                DiffSketchColumn(lines: Self.unifiedLines, layout: .unified)

            case .sideBySide:
                DiffSketchColumn(lines: Self.oldLines, layout: .old)
                    .overlay(alignment: .top) {
                        hairlines
                    }

                ZStack {
                    ForEach(Self.groups.indices, id: \.self) {
                        ribbon(Self.groups[$0])
                    }
                }
                .frame(width: Self.seamWidth)

                DiffSketchColumn(lines: Self.newLines, layout: .new)
            }
        }
        .background(Color(nsColor: .textBackgroundColor))
    }

    /// 旧版一栏里没有行的改动组：在对应的行界画一条与组同色的细线，横贯文本区与行号栏。
    private var hairlines: some View {
        ZStack(alignment: .top) {
            ForEach(Self.groups.indices, id: \.self) { index in
                let group = Self.groups[index]

                if group.old.isEmpty {
                    let edges = DiffSketchColumn.edges(of: group.old)

                    group.change.fill
                        .frame(height: edges.bottom - edges.top)
                        .offset(y: edges.top)
                }
            }
        }
    }

    /// 中缝里连起两栏同一改动组的色带：左端是组在旧版一栏的上下沿，右端是在新版一栏的上下沿。
    ///
    /// 上下沿都是两端水平的 S 形三次曲线，控制点在中缝宽度的 30% 与 70% 处；一侧没有行时，这一端的上下沿就是细线的上下沿。
    ///
    /// - Parameter group: 要连起的改动组。
    private func ribbon(_ group: DiffSketchGroup) -> some View {
        let start = DiffSketchColumn.edges(of: group.old)
        let end = DiffSketchColumn.edges(of: group.new)
        let width = Self.seamWidth

        return Path { path in
            // 上沿从左往右
            path.move(to: CGPoint(x: 0, y: start.top))
            path.addCurve(
                to: CGPoint(x: width, y: end.top),
                control1: CGPoint(x: width * 0.3, y: start.top),
                control2: CGPoint(x: width * 0.7, y: end.top)
            )

            // 下沿从右往左，同一条曲线反着走
            path.addLine(to: CGPoint(x: width, y: end.bottom))
            path.addCurve(
                to: CGPoint(x: 0, y: start.bottom),
                control1: CGPoint(x: width * 0.7, y: end.bottom),
                control2: CGPoint(x: width * 0.3, y: start.bottom)
            )
            path.closeSubpath()
        }
        .fill(group.change.tint)
    }
}

// MARK: - DiffSketchChange

/// 示意图里改动组的种类，决定组的颜色。
private enum DiffSketchChange {
    /// 删除：红色。
    case removed

    /// 新增：绿色。
    case added

    /// 两侧都有行的修改：蓝色。
    case modified

    /// 组的颜色：系统的红、绿、蓝加同样的透明度，铺在改动行、细线与色带上。
    var tint: Color {
        let color: NSColor =
            switch self {
            case .removed: .systemRed
            case .added: .systemGreen
            case .modified: .systemBlue
            }

        return Color(nsColor: color).opacity(0.25)
    }

    /// 改动行与细线的底色：先铺一层背景色盖住行号栏与文本区之间的边线，再叠组的颜色，与中缝的色带连成一片。
    var fill: some View {
        tint.background(Color(nsColor: .textBackgroundColor))
    }
}

// MARK: - DiffSketchLine

/// 示意图里的一行。
private enum DiffSketchLine {
    /// 上下文行；带的数值是文本区里代表文字的横条的宽度。
    case context(CGFloat)

    /// 改动组里的一行：文字横条的宽度与组的种类。
    case changed(CGFloat, DiffSketchChange)

    /// 文本区里代表文字的横条的宽度。
    var width: CGFloat {
        switch self {
        case .context(let width), .changed(let width, _): width
        }
    }

    /// 所在改动组的种类；上下文行为 `nil`。
    var change: DiffSketchChange? {
        guard case .changed(_, let change) = self else { return nil }

        return change
    }
}

// MARK: - DiffSketchGroup

/// 两栏示意图里的一个改动组：在两栏里各自的行范围，按各行的数组下标；一侧没有行时范围为空，下界那一行的上沿就是这一侧的行界。
private struct DiffSketchGroup {
    /// 在旧版一栏的行范围。
    let old: Range<Int>

    /// 在新版一栏的行范围。
    let new: Range<Int>

    /// 组的种类。
    let change: DiffSketchChange
}

// MARK: - DiffSketchColumn

/// 示意图里的一栏：窄的行号栏与文本区，之间隔着 1 pt 的边线，各行自上而下排列，行少时下面留空。
private struct DiffSketchColumn: View {
    /// 一栏的排法。
    enum Layout {
        /// 单栏：行号栏在左，改动行只在文本区铺底色，边线从顶画到底。
        case unified

        /// 两栏的旧版一栏：左右镜像，行号栏在右、贴着中缝；改动行整行铺底色，边线让开改动行。
        case old

        /// 两栏的新版一栏：行号栏在左、贴着中缝；改动行整行铺底色，边线让开改动行。
        case new
    }

    /// 行号栏的宽度，不含与文本区之间的边线。
    private static let gutterWidth: CGFloat = 9

    /// 每行的高度。
    private static let rowHeight: CGFloat = 7

    /// 各行上下留出的边距。
    private static let padding: CGFloat = 2

    /// 这一栏的各行。
    let lines: [DiffSketchLine]

    /// 这一栏的排法。
    let layout: Layout

    /// 各行从顶起排，上下各留边距；边线铺在各行底下，从顶画到底，两栏里被改动行的底色盖住。
    var body: some View {
        VStack(spacing: 0) {
            ForEach(lines.indices, id: \.self) {
                row(lines[$0])
                    .frame(height: Self.rowHeight)
            }
        }
        .padding(.vertical, Self.padding)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
        .background(alignment: layout == .old ? .trailing : .leading) {
            Rectangle()
                .fill(Color(nsColor: .separatorColor))
                .frame(width: 1)
                .padding(layout == .old ? .trailing : .leading, Self.gutterWidth)
        }
    }

    /// 行号栏里代表行号的短横，居中。
    private var lineNumber: some View {
        Capsule()
            .fill(Color(nsColor: .tertiaryLabelColor))
            .frame(width: 5, height: 3)
            .frame(width: Self.gutterWidth)
    }

    /// 一段行在栏里的上下沿，供细线与色带对齐各行；没有行时是这段的行界上下各 0.5 pt，即细线的位置。
    ///
    /// - Parameter rows: 行范围，按各行的数组下标。
    static func edges(of rows: Range<Int>) -> (top: CGFloat, bottom: CGFloat) {
        let top = padding + CGFloat(rows.lowerBound) * rowHeight

        guard !rows.isEmpty else {
            return (top - 0.5, top + 0.5)
        }

        return (top, padding + CGFloat(rows.upperBound) * rowHeight)
    }

    /// 一行：行号栏里代表行号的短横与文本区里代表文字的横条，两者之间空出边线的位置；
    /// 旧版一栏的文本区在左、行号栏在右。两栏里的改动行整行铺组的底色。
    private func row(_ line: DiffSketchLine) -> some View {
        HStack(spacing: 1) {
            if layout == .old {
                text(line)
                lineNumber
            } else {
                lineNumber
                text(line)
            }
        }
        .background {
            if layout != .unified, let change = line.change {
                change.fill
            }
        }
    }

    /// 文本区里代表文字的横条，靠左；单栏的改动行只在文本区铺组的底色。
    ///
    /// - Parameter line: 这一行。
    private func text(_ line: DiffSketchLine) -> some View {
        Capsule()
            .fill(Color(nsColor: .tertiaryLabelColor))
            .frame(width: line.width, height: 3)
            .padding(.leading, 3)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
            .background {
                if layout == .unified, let change = line.change {
                    change.fill
                }
            }
    }
}
