import SwiftUI

// MARK: - DialogMetrics

/// 对话框骨架的度量：头部文字、表单输入列与错误文字共用一条左对齐线。
enum DialogMetrics {
    /// 距对话框左缘 120 pt 的对齐线：内容区没有输入列时，头部与错误文字对齐它。
    static let alignment: CGFloat = 120

    /// 距对话框左缘 116 pt 的输入列：多数表单的标签都不长，输入框从这里开始；标签列更宽的对话框经 `DialogLayout` 另定。
    static let inputColumn: CGFloat = 116

    /// 头部图标与文字的间距。
    static let iconSpacing: CGFloat = 16

    /// 输入框从这个位置开始时标签列的宽度：表单左边距 20 pt，右对齐的标签与输入框相隔 8 pt。
    static func labelWidth(for inputColumn: CGFloat) -> CGFloat {
        inputColumn - 20 - 8
    }

    /// 头部文字与错误文字的左缘：内容区的输入列，没有输入列时是 `alignment`；不小于图标距左 32 时文字的位置。
    static func textLeading(for inputColumn: CGFloat?) -> CGFloat {
        max(inputColumn ?? alignment, 32 + 64 + iconSpacing)
    }
}

// MARK: - HorizontalAlignment + DialogInputColumn

extension HorizontalAlignment {
    /// 对话框输入列左缘的对齐线；没有标出的视图不按输入列排。
    private enum DialogInputColumn: AlignmentID {
        /// 没有标出时取视图的左缘。
        static func defaultValue(in context: ViewDimensions) -> CGFloat {
            context[.leading]
        }
    }

    /// 表单输入列的左缘：``DialogFormRow`` 与 ``DialogFormField`` 在控件左缘标出它，
    /// ``DialogForm`` 与 ``DialogLayout`` 据此在单遍布局内排齐状态行、头部、错误区与备选底栏。
    static let dialogInputColumn = HorizontalAlignment(DialogInputColumn.self)
}

// MARK: - DialogForm

/// 对话框的表单区：一组 `DialogFormRow`、`DialogFormOption` 与 `DialogFormField`，行距 8，左右各留 20 pt，上下默认各留 20 pt；
/// 没有行时整个表单区不占位置。
///
/// 容器值 `isDialogFormStatus` 标出的状态行排在网格之后，不占网格的行距：
/// 没有内容时整行不占高度，表单的底边就是最后一个控件下方的边距。
struct DialogForm<Rows: View>: View {
    /// 第一行上方与最后一行下方的边距：多数表单上下各 20 pt，版式不同的对话框另定。
    var insets: (top: CGFloat, bottom: CGFloat) = (20, 20)

    /// 表单的行。
    @ViewBuilder
    let rows: () -> Rows

    /// 标签列右对齐、输入列左对齐的网格，状态行在单遍布局内接在网格下方。
    var body: some View {
        Group(subviews: rows()) { subviews in
            if !subviews.isEmpty {
                DialogFormStack {
                    Grid(alignment: .leadingFirstTextBaseline, horizontalSpacing: 8, verticalSpacing: 8) {
                        ForEach(subviews.filter { !$0.containerValues.isDialogFormStatus }) { $0 }
                    }

                    ForEach(subviews.filter(\.containerValues.isDialogFormStatus)) { $0 }
                }
                .padding(.horizontal, 20)
                .padding(.top, insets.top)
                .padding(.bottom, insets.bottom)
            }
        }
    }
}

// MARK: - DialogFormStack

/// 表单区的单遍排布：先量出 `Grid` 的高度与输入列左缘，再把状态行放在输入列左侧 20 pt 处，并把输入列透传给外层骨架。
private struct DialogFormStack: Layout {
    /// 状态行相对 `DialogFormStack` 左缘的起点：输入列左侧 20 pt。
    private static func statusLeading(for gridDimensions: ViewDimensions) -> CGFloat {
        let column = gridDimensions[explicit: .dialogInputColumn] ?? (DialogMetrics.alignment - 20)
        return max(column - 20, 0)
    }

    /// 宽度取提议的宽度，高度是网格与全部状态行之和。
    func sizeThatFits(
        proposal: ProposedViewSize,
        subviews: Subviews,
        cache _: inout ()
    ) -> CGSize {
        let width = proposal.width ?? 0

        guard let grid = subviews.first else {
            return .zero
        }

        let gridDimensions = grid.dimensions(in: ProposedViewSize(width: width, height: nil))
        let statusLeading = Self.statusLeading(for: gridDimensions)
        let statusWidth = max(width - statusLeading, 0)

        let statusHeight = subviews.dropFirst().reduce(CGFloat(0)) { total, subview in
            total + subview.sizeThatFits(ProposedViewSize(width: statusWidth, height: nil)).height
        }

        return CGSize(width: width, height: gridDimensions.height + statusHeight)
    }

    /// 网格从顶边开始，状态行依次接在网格下方，左缘缩进到输入列左侧 20 pt 处。
    func placeSubviews(
        in bounds: CGRect,
        proposal _: ProposedViewSize,
        subviews: Subviews,
        cache _: inout ()
    ) {
        guard let grid = subviews.first else {
            return
        }

        let gridDimensions = grid.dimensions(in: ProposedViewSize(width: bounds.width, height: nil))
        grid.place(at: bounds.origin, proposal: ProposedViewSize(width: bounds.width, height: gridDimensions.height))

        let statusLeading = Self.statusLeading(for: gridDimensions)
        let statusWidth = max(bounds.width - statusLeading, 0)
        var y = bounds.minY + gridDimensions.height

        for subview in subviews.dropFirst() {
            let size = subview.sizeThatFits(ProposedViewSize(width: statusWidth, height: nil))

            subview.place(
                at: CGPoint(x: bounds.minX + statusLeading, y: y),
                proposal: ProposedViewSize(width: statusWidth, height: size.height)
            )
            y += size.height
        }
    }

    /// 把 `Grid` 内控件标出的输入列位置透传给外层布局（外层的 `.padding(.horizontal, 20)` 会自动补上左边距）。
    func explicitAlignment(
        of guide: HorizontalAlignment,
        in bounds: CGRect,
        proposal _: ProposedViewSize,
        subviews: Subviews,
        cache _: inout ()
    ) -> CGFloat? {
        guard guide == .dialogInputColumn, let grid = subviews.first else {
            return nil
        }

        let gridDimensions = grid.dimensions(in: ProposedViewSize(width: bounds.width, height: nil))
        return gridDimensions[explicit: .dialogInputColumn].map { bounds.minX + $0 }
    }
}

// MARK: - DialogFormRow

/// 表单的一行：右对齐的标签与它右侧的输入控件。
///
/// 标签列至少宽到让输入列从外层对话框骨架给的位置开始，标签长时输入列随之右移，并报给外层的对话框骨架。
/// 标签在辅助功能里是控件的标题，VoiceOver 读控件时读出标签；控件是只读的文字时，标签与文字本身都读得出，
/// 一组控件时各自保留自己的名称。
struct DialogFormRow<Field: View>: View {
    /// 标签，带冒号。
    let label: String

    /// 标签与控件的竖直对齐；为 nil 时沿用表单的首行基线对齐，多行的文字区用 `.top` 让标签与它的顶边对齐。
    var alignment: VerticalAlignment? = nil

    /// 输入控件。
    @ViewBuilder
    let field: () -> Field

    /// 把标签与控件配成一对的辅助功能命名空间。
    @Namespace
    private var accessibility

    /// 外层对话框骨架给的输入列起点，决定标签列的最小宽度。
    @Environment(\.dialogMinimumInputColumn)
    private var minimumInputColumn

    /// 标签列至少宽到让输入列从 `minimumInputColumn` 开始。
    var body: some View {
        GridRow(alignment: alignment) {
            Text(label)
                .frame(minWidth: DialogMetrics.labelWidth(for: minimumInputColumn), alignment: .trailing)
                .gridColumnAlignment(.trailing)
                .accessibilityLabeledPair(role: .label, id: 0, in: accessibility)

            field()
                .accessibilityLabeledPair(role: .content, id: 0, in: accessibility)
                .alignmentGuide(.dialogInputColumn) { $0[.leading] }
        }
    }
}

// MARK: - DialogFormOption

/// 表单输入列里的勾选框，说明紧跟在下面一行；没有带标签的行时，勾选框本身就是输入列。
///
/// 勾选框一行高 16 pt，方框占满这一行；标题在输入列里放不下时折行，这一行随之加高。
/// 说明 11 pt，左缘对齐勾选框的标题文字，折行到输入列的右缘；勾选框到说明默认 8 pt，说明到下一行 8 pt。
/// 说明用正文色，只在勾选框不可用时随之变灰。
struct DialogFormOption: View {
    /// 勾选框的标题。
    let title: String

    /// 说明；为空时只有勾选框。
    var help = ""

    /// 勾选框到说明的间距；发布分支、发布标签、同步、安全强推与推送版本的 Skip Hooks 是 4。
    var spacing: CGFloat = 8

    /// 勾选状态。
    @Binding
    var isOn: Bool

    /// 不可用时说明变灰。
    @Environment(\.isEnabled)
    private var isEnabled

    /// 标签列留空，勾选框与说明在输入列。
    var body: some View {
        DialogFormField {
            VStack(alignment: .leading, spacing: spacing) {
                Toggle(title, isOn: $isOn)
                    .frame(minHeight: 16)
                    .fixedSize(horizontal: false, vertical: true)

                if !help.isEmpty {
                    Text(help)
                        .font(.system(size: 11))
                        .foregroundStyle(isEnabled ? Color.primary : Color.secondary)
                        .padding(.leading, 19)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        }
    }
}

// MARK: - DialogFormField

/// 表单里没有标签的一行：标签列留空，内容在输入列，如勾选框、说明文字与提交列表。
///
/// 内容靠左、宽度到输入列的右缘；没有带标签的行时，这一行本身就是输入列。
struct DialogFormField<Content: View>: View {
    /// 输入列里的内容。
    @ViewBuilder
    let content: () -> Content

    /// 外层对话框骨架给的输入列起点，决定标签列留空的宽度。
    @Environment(\.dialogMinimumInputColumn)
    private var minimumInputColumn

    /// 标签列放一个只占宽度的空白，内容报为输入列。
    var body: some View {
        GridRow {
            Color.clear
                .frame(width: DialogMetrics.labelWidth(for: minimumInputColumn), height: 0)
                .gridCellUnsizedAxes(.vertical)

            content()
                .frame(maxWidth: .infinity, alignment: .leading)
                .alignmentGuide(.dialogInputColumn) { $0[.leading] }
        }
    }
}

// MARK: - View + DialogFieldWidth

extension View {
    /// 输入列里宽度有上限的控件：不超过上限，靠左；输入列比上限宽时余下的宽度留在控件右侧，标签列不随之变宽。
    ///
    /// - Parameter limit: 宽度上限；为 `.infinity` 时占满输入列。
    func dialogFieldWidth(_ limit: CGFloat) -> some View {
        frame(maxWidth: limit, alignment: .leading)
            .frame(maxWidth: .infinity, alignment: .leading)
    }
}

// MARK: - EnvironmentValues + DialogInputColumn

extension EnvironmentValues {
    /// 表单输入列的起点：标签都不长时输入框从这里开始，由外层的对话框骨架给出。
    @Entry
    var dialogMinimumInputColumn = DialogMetrics.inputColumn
}

// MARK: - ContainerValues + DialogFormStatus

extension ContainerValues {
    /// 是否为表单末尾的状态行，如合并可行性预览：排在网格之后，与上一行的间距由它自己留，没有内容时不占高度。
    @Entry
    var isDialogFormStatus = false
}
