import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - DialogLayout

/// 对话框骨架：自上而下是头部、内容区、错误区、Options 开关与选项区、底栏，段与段之间不留间距，默认宽 480。
/// 底栏的按钮组在这个宽度里放不下时，对话框随之加宽。
///
/// 头部是 64 pt 图标与单行标题、自动折行的说明，服务器仓库在标题下多一行带主机前缀的位置。
/// 头部文字、错误文字与备选底栏的按钮组对齐内容区的输入列，图标挂在头部文字左侧；输入列由 `DialogFormRow`
/// 经 `HorizontalAlignment.dialogInputColumn` 在单遍布局内同步传递，无需二次刷新；
/// 默认从 `DialogMetrics.inputColumn` 开始，标签列更宽的对话框另给起点，标签长时随之右移；
/// 内容区没有输入列时对齐 `DialogMetrics.alignment`。
/// 内容区与选项区的边距由内容自己决定，表单默认上下各留 20 pt；表单末尾状态行由 `DialogForm` 按输入列单遍对齐。
///
/// 几种版本由参数组合出来：
/// - 表单版：内容区是表单
/// - 确认版：没有内容区，只有头部与底栏
/// - 提示版：没有取消动作，底栏只有主按钮，↩ 与 ⎋ 都按它
/// - 备选底栏：给了备选按钮时，取消贴按钮组左端，备选按钮与主按钮贴右端
/// - 可以拉大：内容随窗口变宽变高，多出的高度交给选项区里能伸展的部分
struct DialogLayout<Content: View, Options: View>: View {
    /// 对话框标题，也是 VoiceOver 读出的名称。
    let title: String

    /// 标题下方的说明。
    let message: String

    /// 头部图标；为 nil 时是应用图标。
    let icon: NSImage?

    /// 对话框所属的仓库；服务器仓库在标题下写出带主机前缀的位置。
    let repository: RepositoryLocation?

    /// 对话框的宽度。
    let width: CGFloat

    /// 表单输入列的起点：标签都不长时输入框从这里开始，内容区与选项区的表单都按它排版。
    let inputColumn: CGFloat

    /// 主按钮的标题。
    let submitTitle: String

    /// 取消按钮的标题。
    let cancelTitle: String

    /// 备选按钮的标题与动作；为 nil 时用普通底栏。
    let alternate: (title: String, action: () -> Void)?

    /// 输入校验或加载失败的说明；为 nil 时错误区收起。
    let error: String?

    /// 对话框自己加载数据时底栏左侧的步骤，如 “Loading commits…”；为 nil 时不显示。
    let progress: String?

    /// 底栏左下角帮助按钮打开的官网文章；为 nil 时没有帮助按钮。
    let helpArticle: HelpArticle?

    /// 内容是否合法。
    let canSubmit: Bool

    /// 是否正在提交：主按钮与取消按钮都不可用。
    let submitting: Bool

    /// 对话框所在的窗口能否拉大；能拉大时内容占满窗口的宽度。
    let resizable: Bool

    /// Options 开关的文字。
    let optionsTitle: String

    /// 取消按钮与 ⎋ 的动作；为 nil 时没有取消按钮，⎋ 按主按钮。
    let cancel: (() -> Void)?

    /// 主按钮的动作。
    let submit: () -> Void

    /// 内容区。
    let content: () -> Content

    /// 选项区；为 nil 时没有 Options 开关。
    let options: (() -> Options)?

    /// 选项区是否展开，只在本次对话框里有效。
    @State
    private var optionsExpanded: Bool

    /// 选项区展开时的高度；可以拉大的对话框收起选项区时，窗口减去这个高度。
    @State
    private var optionsHeight: CGFloat = 0

    /// 对话框所在窗口的尺寸跟随；不经 `DialogWindow` 呈现时为 nil。
    @Environment(\.dialogSizing)
    private var sizing

    /// 头部、内容区、错误区、Options 与底栏依次排列。
    ///
    /// 说明、错误区与底栏的进度变化时带上 `DialogAnimation` 的动画，同一次更新里内容区的变化一并在内；
    /// 经 `DialogWindow` 呈现时报上理想尺寸，窗口随之同步变化。
    var body: some View {
        DialogStack(
            width: width,
            hasAlternate: alternate != nil,
            nonAlternateFooterLeading: nonAlternateFooterLeading,
            fillsProposedWidth: resizable,
            fillsProposedHeight: sizing != nil
        ) {
            DialogBodyLayout(defaultWidth: width) {
                header
                    .dialogBodySection(.header)

                formattedContent
                    .dialogBodySection(.content)

                if let error {
                    errorRow(error)
                        .transition(.opacity)
                        .dialogBodySection(.error)
                }

                if let options {
                    optionsToggle
                        .dialogBodySection(.optionsToggle)

                    optionsArea(options)
                        .dialogBodySection(.optionsArea)
                }
            }
            .onGeometryChange(for: CGSize.self) { $0.size } action: { size in
                // 可以拉大的对话框由使用者决定尺寸，只在切换选项区时随之变化
                guard !resizable else {
                    return
                }

                sizing?.fit(CGSize(width: size.width, height: size.height + Self.footerHeight))
            }

            footer
        }
        .overlay(alignment: .bottomLeading) {
            if let helpArticle {
                HelpLink(action: helpArticle.open)
                    .padding(.leading, 20)
                    .padding(.bottom, 20)
            }
        }
        .environment(\.dialogMinimumInputColumn, inputColumn)
        .animation(DialogAnimation.current, value: [message, error, progress])
    }

    /// 创建对话框；不给内容区时是确认版，不给选项区时没有 Options 开关。
    ///
    /// - Parameters:
    ///   - title: 标题。
    ///   - message: 标题下方的说明。
    ///   - icon: 头部图标；为 nil 时是应用图标。
    ///   - repository: 对话框所属的仓库。
    ///   - width: 对话框的宽度。
    ///   - inputColumn: 表单输入列的起点。
    ///   - submitTitle: 主按钮的标题。
    ///   - cancelTitle: 取消按钮的标题。
    ///   - alternate: 备选按钮的标题与动作。
    ///   - error: 输入校验或加载失败的说明。
    ///   - progress: 对话框自己加载数据时的步骤。
    ///   - helpArticle: 帮助按钮打开的官网文章；为 nil 时没有帮助按钮。
    ///   - canSubmit: 内容是否合法。
    ///   - submitting: 是否正在提交。
    ///   - optionsTitle: Options 开关的文字。
    ///   - optionsExpanded: 选项区一开始是否展开。
    ///   - resizable: 对话框所在的窗口能否拉大。
    ///   - cancel: 取消按钮与 ⎋ 的动作；为 nil 时没有取消按钮。
    ///   - submit: 主按钮的动作。
    ///   - content: 内容区。
    ///   - options: 选项区。
    init(
        title: String,
        message: String,
        icon: NSImage? = nil,
        repository: RepositoryLocation? = nil,
        width: CGFloat = 480,
        inputColumn: CGFloat = DialogMetrics.inputColumn,
        submitTitle: String,
        cancelTitle: String = AppLocalization.text("action.cancel"),
        alternate: (title: String, action: () -> Void)? = nil,
        error: String? = nil,
        progress: String? = nil,
        helpArticle: HelpArticle? = nil,
        canSubmit: Bool = true,
        submitting: Bool = false,
        optionsTitle: String = AppLocalization.text("dialog.options"),
        optionsExpanded: Bool = false,
        resizable: Bool = false,
        cancel: (() -> Void)?,
        submit: @escaping () -> Void,
        @ViewBuilder content: @escaping () -> Content = { EmptyView() },
        options: (() -> Options)? = (() -> EmptyView)?.none
    ) {
        self.title = title
        self.message = message
        self.icon = icon
        self.repository = repository
        self.width = width
        self.inputColumn = inputColumn
        self.submitTitle = submitTitle
        self.cancelTitle = cancelTitle
        self.alternate = alternate
        self.error = error
        self.progress = progress
        self.helpArticle = helpArticle
        self.canSubmit = canSubmit
        self.submitting = submitting
        self.resizable = resizable
        self.optionsTitle = optionsTitle
        self.cancel = cancel
        self.submit = submit
        self.content = content
        self.options = options
        _optionsExpanded = State(initialValue: optionsExpanded)
    }
}

// MARK: - Sections

extension DialogLayout {
    /// 普通底栏左侧内容的起点：距左 20，有帮助按钮时让到按钮右侧 8 pt。
    private var nonAlternateFooterLeading: CGFloat {
        helpArticle == nil ? 20 : 20 + Self.helpButtonSize + 8
    }

    /// 内容区：13 pt 的字。
    private var formattedContent: some View {
        content()
            .font(.system(size: 13))
    }

    /// 高 34 的开关行：17 pt 的披露三角距左 20，右侧 4 pt 是文字，点文字也能切换。
    private var optionsToggle: some View {
        Toggle(optionsTitle, isOn: animatedOptionsExpanded)
            .toggleStyle(DialogDisclosureStyle())
            .padding(.leading, 20)
            .frame(maxWidth: .infinity, minHeight: 34, maxHeight: 34, alignment: .leading)
    }

    /// 切换选项区时带上 `DialogAnimation` 的动画；可以拉大的对话框窗口随之减去或加回选项区的高度。
    private var animatedOptionsExpanded: Binding<Bool> {
        Binding(
            get: { optionsExpanded },
            set: { expanded in
                if resizable {
                    sizing?.toggleOptions(expanded: expanded, optionsHeight: optionsHeight)
                }

                DialogAnimation.perform {
                    optionsExpanded = expanded
                }
            }
        )
    }

    /// 左侧是加载中的步骤，右侧是取消与主按钮；给了备选按钮时换成备选底栏，取消在左端。高 53，按钮距顶 12。
    ///
    /// 主按钮与它左侧的按钮相隔 12，转圈与步骤文字相隔 8。
    /// 有帮助文章时左下角是系统的帮助按钮，距左、距底各 20，加载中的步骤排在它右侧 8 pt。
    private var footer: some View {
        HStack(spacing: 8) {
            if alternate == nil, let progress {
                ProgressView()
                    .controlSize(.small)

                Text(progress)
                    .font(.system(size: 13))
            }

            // 备选底栏的取消贴按钮组左端，与右侧的两个按钮之间是空白
            if alternate != nil, let cancel {
                cancelButton(cancel)
            }

            Spacer(minLength: 0)

            HStack(spacing: 12) {
                if alternate == nil, let cancel {
                    cancelButton(cancel)
                }

                if let alternate {
                    footerButton(alternate.title, action: alternate.action)
                        .disabled(submitting)
                }

                footerButton(submitTitle, action: submit)
                    .keyboardShortcut(.defaultAction)
                    .disabled(!canSubmit || submitting)
            }
        }
        .padding(.trailing, 20)
        .padding(.top, 12)
        .frame(height: Self.footerHeight, alignment: .top)
        .background {
            // 没有取消按钮时 ⎋ 也按主按钮
            if cancel == nil {
                Button(action: submit) {
                    EmptyView()
                }
                .keyboardShortcut(.cancelAction)
                .disabled(!canSubmit || submitting)
                .opacity(0)
                .accessibilityHidden(true)
            }
        }
    }

    /// 选项区的边线：`general_border_color`，带黑色、25% 不透明度、模糊半径 4 的阴影。
    private var optionsBorder: some View {
        Rectangle()
            .fill(AppPalette.color("general_border_color"))
            .frame(height: 1)
            .shadow(color: .black.opacity(0.25), radius: 4)
    }

    /// 图标距顶 20，右侧 16 pt 是标题、服务器仓库的位置与说明；说明至少高 38、距头部底边 12，右边距 20。
    ///
    /// 图标下方不留这段边距；说明不超过两行时头部高 95。
    private var header: some View {
        HStack(alignment: .top, spacing: DialogMetrics.iconSpacing) {
            Image(nsImage: icon ?? AppIconController.displayedIcon())
                .resizable()
                .frame(width: 64, height: 64)
                .accessibilityHidden(true)

            VStack(alignment: .leading, spacing: 8) {
                Text(title)
                    .font(.system(size: 14, weight: .bold))
                    .lineLimit(1)

                // 服务器仓库在标题下写出带主机前缀的位置，本机仓库没有这一行
                if let repository, repository.host != nil {
                    Text(repository.displayPath)
                        .font(.system(size: 13))
                        .textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                }

                // 先给出至少 38 的高度再固定：可以拉大的窗口问最小尺寸时，说明也按整段文字的高度回答
                Text(message)
                    .font(.system(size: 13))
                    .textSelection(.enabled)
                    .frame(minHeight: 38, alignment: .topLeading)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.bottom, 12)
        }
        .padding(.trailing, 20)
        .padding(.top, 20)
    }

    /// 黄色警告图标挂在对齐线左侧 4 pt，原因文字从对齐线开始，右边距 20。
    ///
    /// 文字比图标低 1、至少高 51，这一行至少高 52。
    private func errorRow(_ error: String) -> some View {
        HStack(alignment: .top, spacing: 4) {
            Image(systemName: "exclamationmark.triangle.fill")
                .resizable()
                .scaledToFit()
                .foregroundStyle(.yellow)
                .frame(width: 18, height: 18)
                .accessibilityHidden(true)

            Text(Self.linkingURLs(in: error))
                .font(.system(size: 12))
                .foregroundStyle(.secondary)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: .infinity, minHeight: 51, alignment: .topLeading)
                .padding(.top, 1)
        }
        .padding(.trailing, 20)
    }

    /// 选项区上下各留 8 pt；展开时整块填次要背景色，上下各一条带阴影的 1 pt 边线。
    private func optionsArea(_ options: () -> Options) -> some View {
        VStack(spacing: 0) {
            if optionsExpanded {
                options()
                    .font(.system(size: 13))
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(AppPalette.color("general_secondary_background_color"))
                    .overlay(alignment: .top) { optionsBorder }
                    .overlay(alignment: .bottom) { optionsBorder }
                    .onGeometryChange(for: CGFloat.self) { $0.size.height } action: { optionsHeight = $0 }
            }
        }
        .padding(.vertical, 8)
    }

    /// 取消按钮：响应 ⎋，提交中不可用。
    private func cancelButton(_ action: @escaping () -> Void) -> some View {
        footerButton(cancelTitle, action: action)
            .keyboardShortcut(.cancelAction)
            .disabled(submitting)
    }

    /// 最小 70 pt 宽的按钮：文字至少 46 pt，加上按钮左右各 12 pt 的边距正好 70；文字长时随之加宽。
    private func footerButton(_ title: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .frame(minWidth: 46)
        }
        .fixedSize()
    }
}

// MARK: - Helpers

extension DialogLayout {
    /// 底栏的高度。
    private static var footerHeight: CGFloat {
        53
    }

    /// 系统帮助按钮的边长。
    private static var helpButtonSize: CGFloat {
        24
    }

    /// 文字里的网址写成可点的链接。
    private static func linkingURLs(in text: String) -> AttributedString {
        var attributed = AttributedString(text)

        guard let detector = try? NSDataDetector(types: NSTextCheckingResult.CheckingType.link.rawValue) else {
            return attributed
        }

        for match in detector.matches(in: text, range: NSRange(text.startIndex..., in: text)) {
            guard
                let url = match.url,
                let range = Range(match.range, in: text),
                let linkRange = Range(range, in: attributed)
            else {
                continue
            }

            attributed[linkRange].link = url
        }

        return attributed
    }
}

// MARK: - DialogDisclosureStyle

/// Options 开关：系统的披露三角加文字，整行都能点。
///
/// 辅助功能里是一个以文字为名称的勾选框，勾上表示展开。
private struct DialogDisclosureStyle: ToggleStyle {
    /// 17 × 17 的披露三角，右侧 4 pt 是 13 pt 的文字。
    func makeBody(configuration: Configuration) -> some View {
        Button {
            configuration.isOn.toggle()
        } label: {
            HStack(spacing: 4) {
                DisclosureTriangle(isExpanded: configuration.isOn)
                    .frame(width: 17, height: 17)

                configuration.label
                    .font(.system(size: 13))
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}

// MARK: - DisclosureTriangle

/// 只用来显示的系统披露三角；点击交给外层的开关。
private struct DisclosureTriangle: NSViewRepresentable {
    /// 是否画成展开的样子。
    let isExpanded: Bool

    /// 不接收点击、不进入辅助功能的披露按钮。
    func makeNSView(context _: Context) -> NSButton {
        let button = PassthroughButton(title: "", target: nil, action: nil)
        button.bezelStyle = .disclosure
        button.setButtonType(.pushOnPushOff)
        button.setAccessibilityElement(false)
        return button
    }

    /// 同步展开状态。
    func updateNSView(_ button: NSButton, context _: Context) {
        button.state = isExpanded ? .on : .off
    }
}

// MARK: - PassthroughButton

/// 不接收点击的按钮，点击落到下面的视图上。
private final class PassthroughButton: NSButton {
    /// 永远不命中。
    override func hitTest(_: NSPoint) -> NSView? {
        nil
    }
}

// MARK: - DialogBodySection

/// 对话框上半段各区块的角色，决定 `DialogBodyLayout` 中哪几块负责给出输入列、哪几块据此对齐。
private enum DialogBodySection {
    /// 图标、标题与说明。
    case header

    /// 内容区。
    case content

    /// 错误说明。
    case error

    /// Options 开关。
    case optionsToggle

    /// Options 选项区。
    case optionsArea
}

// MARK: - DialogBodySectionKey

/// 标注子视图在 `DialogBodyLayout` 中所属区块的布局键。
private struct DialogBodySectionKey: LayoutValueKey {
    /// 默认按内容区处理。
    static let defaultValue = DialogBodySection.content
}

// MARK: - View + DialogBodySection

extension View {
    /// 标记该视图在 `DialogBodyLayout` 中的区块角色。
    fileprivate func dialogBodySection(_ section: DialogBodySection) -> some View {
        layoutValue(key: DialogBodySectionKey.self, value: section)
    }
}

// MARK: - DialogBodyLayout

/// 对话框上半段的单遍排布：先量出内容区与选项区的输入列左缘，再据此同时定出头部、错误区与备选底栏共享的对齐线。
private struct DialogBodyLayout: Layout {
    /// 未给提议宽度时使用的默认宽度。
    let defaultWidth: CGFloat

    /// 各区块相对对话框左缘的起点：头部左端是 64 pt 图标，错误区左端是 18 pt 图标，其余通栏从 0 开始。
    private static func leadingOffset(for section: DialogBodySection, alignment: CGFloat) -> CGFloat {
        switch section {
        case .header: alignment - DialogMetrics.iconSpacing - 64
        case .error: alignment - 4 - 18
        case .content, .optionsToggle, .optionsArea: 0
        }
    }

    /// 测量总高度：先取输入列算出对齐线，再按各自起始横坐标后的剩余宽度量出头部与错误区高度。
    func sizeThatFits(
        proposal: ProposedViewSize,
        subviews: Subviews,
        cache _: inout ()
    ) -> CGSize {
        let width = proposal.width ?? defaultWidth
        let alignment = resolvedAlignment(in: subviews, width: width)

        let height = subviews.reduce(CGFloat(0)) { total, subview in
            let leading = Self.leadingOffset(for: subview[DialogBodySectionKey.self], alignment: alignment)
            let itemWidth = max(width - leading, 0)

            return total + subview.sizeThatFits(ProposedViewSize(width: itemWidth, height: nil)).height
        }

        return CGSize(width: width, height: height)
    }

    /// 自上而下放置各区块，头部与错误区在首遍排版即刻落在最终对齐线位置。
    func placeSubviews(
        in bounds: CGRect,
        proposal _: ProposedViewSize,
        subviews: Subviews,
        cache _: inout ()
    ) {
        let alignment = resolvedAlignment(in: subviews, width: bounds.width)
        var y = bounds.minY

        for subview in subviews {
            let leading = Self.leadingOffset(for: subview[DialogBodySectionKey.self], alignment: alignment)
            let itemWidth = max(bounds.width - leading, 0)
            let size = subview.sizeThatFits(ProposedViewSize(width: itemWidth, height: nil))

            subview.place(
                at: CGPoint(x: bounds.minX + leading, y: y),
                proposal: ProposedViewSize(width: itemWidth, height: size.height)
            )
            y += size.height
        }
    }

    /// 把算出的对齐线经 `.dialogInputColumn` 透传给外层的 `DialogStack`，供备选底栏对齐使用。
    func explicitAlignment(
        of guide: HorizontalAlignment,
        in bounds: CGRect,
        proposal: ProposedViewSize,
        subviews: Subviews,
        cache _: inout ()
    ) -> CGFloat? {
        guard guide == .dialogInputColumn else {
            return nil
        }

        let width = proposal.width ?? bounds.width
        return bounds.minX + resolvedAlignment(in: subviews, width: width)
    }

    /// 从内容区与展开后的选项区读取最靠左的输入列；都没有输入列时回落到 `DialogMetrics.alignment`。
    private func resolvedAlignment(in subviews: Subviews, width: CGFloat) -> CGFloat {
        let columns = subviews.compactMap { subview -> CGFloat? in
            let section = subview[DialogBodySectionKey.self]

            guard section == .content || section == .optionsArea else {
                return nil
            }

            return subview.dimensions(in: ProposedViewSize(width: width, height: nil))[explicit: .dialogInputColumn]
        }

        return DialogMetrics.textLeading(for: columns.min())
    }
}

// MARK: - DialogStack

/// 骨架的两段：上面是头部到选项区，下面是底栏，宽度取指定宽度与底栏理想宽度中较大的一个。
///
/// 按钮文字较长的语言里，底栏的按钮组可能在指定宽度里放不下，对话框随之加宽，上面一段按同一宽度排版；
/// 可以拉大的对话框再占满窗口给的宽度，高度有富余时都交给上面一段。
///
/// 经 `DialogWindow` 呈现时占满窗口的高度：窗口在动画中高于或矮于内容时，上面一段贴着顶边，底栏贴着底边。
private struct DialogStack: Layout {
    /// 指定的宽度。
    let width: CGFloat

    /// 是否使用备选底栏：为真时底栏按钮区从输入列对齐线开始。
    let hasAlternate: Bool

    /// 普通底栏左侧按钮与进度文字的起点。
    let nonAlternateFooterLeading: CGFloat

    /// 是否占满提议的宽度：可以拉大的对话框拉宽后，内容随窗口变宽。
    let fillsProposedWidth: Bool

    /// 是否占满提议的高度：窗口的尺寸由骨架报上的理想尺寸驱动，内容不再在窗口里上下居中。
    let fillsProposedHeight: Bool

    /// 宽度取指定宽度与底栏理想宽度中较大的一个，高度是两段之和；占满提议的高度时取提议的高度。
    ///
    /// 提议的高度为零时是在问最小尺寸，可以拉大的窗口据此限制最小尺寸，这时仍按两段之和回答。
    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache _: inout ()) -> CGSize {
        let resolved = resolvedWidth(subviews, proposed: proposal.width)

        if fillsProposedHeight, let height = proposal.height, height.isFinite, height > 0 {
            return CGSize(width: resolved, height: height)
        }

        let leading = footerLeading(subviews, width: resolved)
        let footer = footerHeight(subviews, width: max(resolved - leading, 0))

        let body = subviews[0].sizeThatFits(ProposedViewSize(
            width: resolved,
            height: proposal.height.map { max($0 - footer, 0) }
        ))

        return CGSize(width: resolved, height: body.height + footer)
    }

    /// 上面一段从顶边开始，底栏紧接在它下面；占满提议的高度时底栏贴着底边。
    func placeSubviews(in bounds: CGRect, proposal _: ProposedViewSize, subviews: Subviews, cache _: inout ()) {
        let resolved = resolvedWidth(subviews, proposed: bounds.width)
        let leading = footerLeading(subviews, width: resolved)
        let footerWidth = max(resolved - leading, 0)
        let footer = footerHeight(subviews, width: footerWidth)

        // 不能拉大的对话框占满窗口时，上面一段始终按理想高度排，不随动画中的窗口高度压缩或拉伸
        let bodyProposal = ProposedViewSize(
            width: resolved,
            height: fillsProposedHeight && !fillsProposedWidth ? nil : max(bounds.height - footer, 0)
        )

        let body = subviews[0].sizeThatFits(bodyProposal)

        subviews[0].place(at: bounds.origin, proposal: bodyProposal)

        let footerTop = fillsProposedHeight ? bounds.maxY - footer : bounds.minY + body.height

        subviews[1].place(
            at: CGPoint(x: bounds.minX + leading, y: footerTop),
            proposal: ProposedViewSize(width: footerWidth, height: footer)
        )
    }

    /// 指定宽度与底栏理想宽度（含左侧对齐起点的缩进）中较大的一个；占满提议的宽度时，提议的宽度更大就取它。
    private func resolvedWidth(_ subviews: Subviews, proposed: CGFloat?) -> CGFloat {
        let candidate: CGFloat =
            if fillsProposedWidth, let proposed, proposed.isFinite {
                max(width, proposed)
            } else {
                width
            }

        let leading = footerLeading(subviews, width: candidate)
        let fitting = max(width, leading + subviews[1].sizeThatFits(.unspecified).width)

        guard fillsProposedWidth, let proposed, proposed.isFinite else {
            return fitting
        }

        return max(fitting, proposed)
    }

    /// 底栏按钮区左缘相对对话框左缘的起点。
    private func footerLeading(_ subviews: Subviews, width: CGFloat) -> CGFloat {
        guard hasAlternate else {
            return nonAlternateFooterLeading
        }

        let bodyDimensions = subviews[0].dimensions(in: ProposedViewSize(width: width, height: nil))
        return bodyDimensions[explicit: .dialogInputColumn] ?? DialogMetrics.alignment
    }

    /// 底栏在这个可用宽度下的高度。
    private func footerHeight(_ subviews: Subviews, width: CGFloat) -> CGFloat {
        subviews[1].sizeThatFits(ProposedViewSize(width: width, height: nil)).height
    }
}
