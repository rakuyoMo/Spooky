import AppKit
import SpookyDomain
import SwiftUI

// MARK: - SizeObservingHostingView

/// 监听 SwiftUI 内容固有尺寸变化的托管视图，由外层文档视图显式管理 frame，不引入外部 Auto Layout 约束。
final class SizeObservingHostingView<Content: View>: NSHostingView<Content> {
    /// 固有内容尺寸失效时通知外层文档视图标脏并触发重排。
    var onSizeInvalidated: (() -> Void)?

    /// 测量或初始化期间抑制重复尺寸失效回调，防止布局循环。
    var suppressesInvalidation = false

    /// 当前 `rootView` 绑定的固定布局宽度，宽度改变时用于判断是否需重建容器提议宽度。
    var hostedWidth: CGFloat = 0

    /// 允许的最小槽位高度下限（头部为 0，文件行为 1），与文档视图的测量夹紧口径一致。
    var minimumHeight: CGFloat = 0

    /// 创建托管视图并固定仅由固有内容尺寸驱动测量。
    required init(rootView: Content) {
        super.init(rootView: rootView)

        sizingOptions = [.intrinsicContentSize]
        translatesAutoresizingMaskIntoConstraints = true
    }

    /// 托管视图仅支持代码构造。
    @available(*, unavailable)
    required init?(coder _: NSCoder) {
        fatalError("SizeObservingHostingView 仅从代码构造")
    }

    /// SwiftUI 子树固有尺寸改变时通知外层文档视图重测对应槽位。
    override func invalidateIntrinsicContentSize() {
        super.invalidateIntrinsicContentSize()

        if !suppressesInvalidation {
            onSizeInvalidated?()
        }
    }

    /// 内部 `@State`、`@AppStorage` 或异步解码引起内容高度变化时，即使 `NSHostingView` 未显式触发
    /// `invalidateIntrinsicContentSize()`，也能在布局完成后立即通知外层文档视图重测与补偿锚点。
    override func layout() {
        super.layout()

        guard !suppressesInvalidation, bounds.width > 0 else {
            return
        }

        let intrinsicHeight = intrinsicContentSize.height
        let rawHeight = intrinsicHeight >= 0 && intrinsicHeight.isFinite
            ? intrinsicHeight
            : fittingSize.height
        let desiredHeight = max(minimumHeight, rawHeight.isFinite ? ceil(rawHeight) : minimumHeight)

        if abs(desiredHeight - bounds.height) >= 0.5 {
            onSizeInvalidated?()
        }
    }
}

// MARK: - ChangesetRowHeightMemory

/// 单文件行按展开 / 收起分别记忆的真实测量高度；卸载后保留记录，滑回或重展开时零高度跳变。
struct ChangesetRowHeightMemory: Equatable {
    /// 收起态最近一次测得的完整行高（含底部分隔线）。
    var collapsedHeight: CGFloat?

    /// 展开态最近一次测得的完整行高（含底部分隔线）。
    var expandedHeight: CGFloat?

    /// 按当前展开状态取出最佳高度估计。
    ///
    /// - Parameters:
    ///   - isExpanded: 文件行当前是否展开。
    ///   - defaultCollapsed: 尚未测过收起态时的默认高度。
    ///   - defaultExpanded: 尚未测过展开态时的默认高度。
    func estimatedHeight(
        isExpanded: Bool,
        defaultCollapsed: CGFloat,
        defaultExpanded: CGFloat
    ) -> CGFloat {
        if isExpanded {
            return expandedHeight ?? defaultExpanded
        }

        return collapsedHeight ?? defaultCollapsed
    }

    /// 写入一次真实测量结果。
    ///
    /// - Parameters:
    ///   - height: 本次测得的完整行高。
    ///   - isExpanded: 测量时该行是否处于展开状态。
    mutating func record(height: CGFloat, isExpanded: Bool) {
        if isExpanded {
            expandedHeight = height
        } else {
            collapsedHeight = height
        }
    }
}

// MARK: - ChangesetDocumentConfiguration

/// 由 `ChangesetFileList` 传入 `ChangesetDocumentView` 的最新只读视图快照与回调集合。
@MainActor
struct ChangesetDocumentConfiguration {
    /// 变更集身份标识；切换不同提交、比较或储藏时变化，同一身份的后台刷新保持不变。
    let scrollIdentity: AnyHashable?

    /// 按显示顺序排列的变更文件列表。
    let files: [CommitFileChange]

    /// 当前文件行选区。
    let selection: ChangesetFileSelection

    /// 当前展开的文件路径集合。
    let expandedPaths: Set<String>

    /// 从外层 `NSViewRepresentable` 捕获的 SwiftUI 环境快照，用于完整透传至子托管视图。
    let environment: EnvironmentValues

    /// 构造头部 SwiftUI 视图的闭包。
    let makeHeaderView: () -> AnyView

    /// 构造单文件行 SwiftUI 视图的闭包。
    let makeRowView: (CommitFileChange, NSColor?, Bool) -> AnyView

    /// 键盘导航或点选修改选区后写回外层绑定的回调。
    let onSelectionChange: (ChangesetFileSelection) -> Void

    /// 视口与预加载区展开文件优先级变化时通知上层调度器的回调。
    let onPriorityChange: (([String], [String]) -> Void)?
}

// MARK: - ChangesetScrollView

/// 承载 `ChangesetDocumentView` 的无边框透明原生滚动视图，在布局时同步视口宽度并驱动首帧挂载。
final class ChangesetScrollView: NSScrollView {
    /// 完成剪裁视图布局后同步文档视图宽度与可见区挂载，保证无窗口测试也能在首帧完成排版。
    override func layout() {
        super.layout()

        if let document = documentView as? ChangesetDocumentView {
            document.syncViewportWidthAndLayoutIfNeeded()
        }
    }
}

// MARK: - ChangesetDocumentView

/// 变更集列表的 AppKit 翻转文档视图：统一管理头部与文件行宿主、高度记忆表、三区迟滞挂载、
/// 原子滚动锚点补偿、键盘导航与按需焦点移交。
final class ChangesetDocumentView: NSView {
    /// 收起文件行的默认高度估计（30 pt 文件行 + 1 pt 分隔线）。
    static let defaultCollapsedRowHeight: CGFloat = 31

    /// 展开文件行尚未测高时的默认估计（30 pt 文件行 + 32 pt 加载占位 + 1 pt 分隔线）。
    static let defaultExpandedRowHeight: CGFloat = 63

    /// 单文件行标题栏高度，用于键盘导航完整可见性判定。
    static let rowHeaderHeight: CGFloat = 30

    /// Zone 2 增量预载单批时间预算，避免阻塞主线程惯性滑动。
    static let preloadBatchBudget = Duration.milliseconds(4)

    /// 最新一份由 SwiftUI 桥接层下发的配置快照。
    var configuration: ChangesetDocumentConfiguration?

    /// 当前文件列表按路径索引的快速查找表。
    var fileByPath: [String: CommitFileChange] = [:]

    /// 变更集头部专用托管视图。
    var headerHost: SizeObservingHostingView<AnyView>?

    /// 按文件路径独立持有的行托管视图表（绝不跨文件复写 `rootView`）。
    var rowHosts: [String: SizeObservingHostingView<AnyView>] = [:]

    /// 最近一次测得的头部高度。
    var measuredHeaderHeight: CGFloat = 0

    /// 跨滚出卸载保留的逐文件高度记忆表。
    var measuredHeights: [String: ChangesetRowHeightMemory] = [:]

    /// Zone 2 异步预载阶段已完成测量、待下一次 `layout()` 合并并触发锚点补偿的高度暂存表。
    var pendingPreloadHeights: [String: (height: CGFloat, isExpanded: Bool)] = [:]

    /// 头部槽位是否需要重测。
    var dirtyHeader = true

    /// 需在下一次 `layout()` 重测高度的已挂载文件路径集合。
    var dirtyPaths = Set<String>()

    /// 上一次完成布局后的全部槽位纵向几何，供下一次重排捕获滚动锚点。
    var slotFrames: [ChangesetSlotFrame] = []

    /// 上一次布局使用的有效文档宽度。
    var lastLaidOutWidth: CGFloat = 0

    /// 上一次生效的滚动身份，用于区分切换对象与同对象刷新。
    var lastScrollIdentity: AnyHashable?

    /// 是否已完成过至少一次有效布局（首次挂载不做锚点补偿）。
    var hasCompletedInitialLayout = false

    /// 防止 `layout()` 重入。
    var isLayingOut = false

    /// 原子修正滚动偏移与文档高度期间抑制 `boundsDidChangeNotification` 递归。
    var isAdjustingScrollOrigin = false

    /// 是否已向主队列安排下一批 Zone 2 增量预载。
    var preloadScheduled = false

    /// 等待 Zone 2 增量预载挂载的路径队列（按距视口中心由近及远）。
    var pendingPreloadPaths: [String] = []

    /// 用户主动点击展开 / 收起的行路径；用户滚动或切换对象时清空。
    var activeUserTogglePath: String?

    /// 文档视图当前是否为窗口第一响应者，决定选区高亮是否使用强调色。
    var isDocumentFocused = false

    /// 上一次已回调给调度器的视口展开路径列表。
    var lastReportedVisible: [String] = []

    /// 上一次已回调给调度器的预载区展开路径列表。
    var lastReportedOverscan: [String] = []

    /// 使用与滚动内容一致的自上而下坐标系。
    override var isFlipped: Bool {
        true
    }

    /// 仅在用户主动点选文件行时通过 `makeFirstResponder` 接收键盘焦点。
    override var acceptsFirstResponder: Bool {
        true
    }

    /// 创建空的变更集文档视图。
    init() {
        super.init(frame: .zero)
    }

    /// 文档视图仅支持代码构造。
    @available(*, unavailable)
    required init?(coder _: NSCoder) {
        fatalError("ChangesetDocumentView 仅从代码构造")
    }

    /// 挂载到滚动容器后开始监听滚动位置与视口尺寸变化。
    override func viewDidMoveToSuperview() {
        super.viewDidMoveToSuperview()

        rebindNotifications()
    }

    /// 挂载或脱离窗口时同步窗口激活监听与第一响应者状态。
    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()

        rebindNotifications()
        isDocumentFocused = window?.firstResponder === self
        refreshMountedRowAppearances()
    }

    /// 应用最新配置快照：按 `scrollIdentity` 决定归零或保位，并原地更新在屏宿主内容。
    ///
    /// - Parameter configuration: 最新的变更集配置快照。
    func apply(_ configuration: ChangesetDocumentConfiguration) {
        let shouldReset = ChangesetScrollAnchor.shouldResetScroll(
            previousIdentity: lastScrollIdentity,
            newIdentity: configuration.scrollIdentity
        )

        if shouldReset {
            resetForNewIdentity()
        }

        lastScrollIdentity = configuration.scrollIdentity
        self.configuration = configuration

        var lookup: [String: CommitFileChange] = [:]
        lookup.reserveCapacity(configuration.files.count)

        for file in configuration.files {
            lookup[file.path] = file
        }

        fileByPath = lookup

        // 移除已不在当前文件列表中的旧挂载宿主（例如被变更集搜索过滤掉的文件）。
        let removedPaths = rowHosts.keys.filter { lookup[$0] == nil }

        for path in removedPaths {
            unmountRow(path)
        }

        // 原地更新头部与已挂载文件行的内容与环境快照。
        let activeWidth = lastLaidOutWidth > 0 ? lastLaidOutWidth : currentViewportWidth()

        if let headerHost, activeWidth > 0 {
            updateHeaderHost(headerHost, configuration: configuration, width: activeWidth)
            dirtyHeader = true
        }

        if activeWidth > 0 {
            let style = currentSelectionStyle()

            for (path, host) in rowHosts {
                guard let file = lookup[path] else {
                    continue
                }

                let selected = configuration.selection.paths.contains(path)
                updateRowHost(
                    host,
                    file: file,
                    selectionColor: selected ? style.color : nil,
                    emphasized: style.emphasized,
                    configuration: configuration,
                    width: activeWidth
                )
                dirtyPaths.insert(path)
            }
        }

        needsLayout = true
    }

    /// 仅在存在视口宽度变化或待处理脏槽时触发同步排版。
    func syncViewportWidthAndLayoutIfNeeded() {
        guard !isLayingOut, configuration != nil else {
            return
        }

        let width = currentViewportWidth()

        guard width > 0 else {
            return
        }

        if abs(width - lastLaidOutWidth) >= 0.5 || !hasCompletedInitialLayout || needsLayout {
            needsLayout = true
            layoutSubtreeIfNeeded()
        }
    }

    /// 将外层 SwiftUI 环境与固定布局宽度包装到延迟构造的子视图闭包上。
    func wrapHostedContent(
        width: CGFloat,
        environment: EnvironmentValues,
        makeContent: @escaping () -> AnyView
    ) -> AnyView {
        AnyView(
            HostedSlotView(
                environment: environment,
                width: width,
                makeContent: makeContent
            )
        )
    }

    /// 原地更新头部托管视图的内容构造闭包、环境与固定布局宽度。
    func updateHeaderHost(
        _ host: SizeObservingHostingView<AnyView>,
        configuration: ChangesetDocumentConfiguration,
        width: CGFloat
    ) {
        host.hostedWidth = width
        host.rootView = wrapHostedContent(
            width: width,
            environment: configuration.environment,
            makeContent: configuration.makeHeaderView
        )
    }

    /// 原地更新单文件行托管视图的内容构造闭包、选区样式、环境与固定布局宽度。
    func updateRowHost(
        _ host: SizeObservingHostingView<AnyView>,
        file: CommitFileChange,
        selectionColor: NSColor?,
        emphasized: Bool,
        configuration: ChangesetDocumentConfiguration,
        width: CGFloat
    ) {
        let makeRowView = configuration.makeRowView
        host.hostedWidth = width
        host.rootView = wrapHostedContent(
            width: width,
            environment: configuration.environment
        ) {
            makeRowView(file, selectionColor, emphasized)
        }
    }

    /// 计算当前选区底色与是否使用强调白字。
    func currentSelectionStyle() -> (color: NSColor, emphasized: Bool) {
        let isKey = window?.isKeyWindow ?? false
        let emphasized = isKey && isDocumentFocused
        let color = NSColor.listSelection(
            emphasized: emphasized,
            key: isKey,
            background: .windowBackgroundColor
        )

        return (color, emphasized)
    }

    /// 卸载指定路径的行托管视图并保留其高度记忆。
    func unmountRow(_ path: String) {
        if let host = rowHosts.removeValue(forKey: path) {
            host.onSizeInvalidated = nil
            host.removeFromSuperview()
        }

        dirtyPaths.remove(path)
        pendingPreloadHeights.removeValue(forKey: path)
    }

    /// 切换不同 `scrollIdentity` 时彻底释放旧行、清空高度表并将滚动原点归零。
    private func resetForNewIdentity() {
        for path in Array(rowHosts.keys) {
            unmountRow(path)
        }

        measuredHeights.removeAll()
        pendingPreloadHeights.removeAll()
        pendingPreloadPaths.removeAll()
        dirtyPaths.removeAll()
        slotFrames.removeAll()
        dirtyHeader = true
        hasCompletedInitialLayout = false
        activeUserTogglePath = nil
        lastReportedVisible = []
        lastReportedOverscan = []

        if let scrollView = enclosingScrollView {
            isAdjustingScrollOrigin = true
            defer { isAdjustingScrollOrigin = false }

            scrollView.contentView.scroll(to: .zero)
            scrollView.reflectScrolledClipView(scrollView.contentView)
        }
    }

    /// 重新绑定 `NSClipView` 与 `NSWindow` 的系统通知，脱离视图树时自动移除旧观察者。
    private func rebindNotifications() {
        NotificationCenter.default.removeObserver(self)

        if let clipView = enclosingScrollView?.contentView {
            clipView.postsBoundsChangedNotifications = true
            clipView.postsFrameChangedNotifications = true

            NotificationCenter.default.addObserver(
                self,
                selector: #selector(handleScrollBoundsChanged(_:)),
                name: NSView.boundsDidChangeNotification,
                object: clipView
            )

            NotificationCenter.default.addObserver(
                self,
                selector: #selector(handleViewportFrameChanged(_:)),
                name: NSView.frameDidChangeNotification,
                object: clipView
            )
        }

        if let window {
            NotificationCenter.default.addObserver(
                self,
                selector: #selector(handleWindowKeyStateChanged(_:)),
                name: NSWindow.didBecomeKeyNotification,
                object: window
            )

            NotificationCenter.default.addObserver(
                self,
                selector: #selector(handleWindowKeyStateChanged(_:)),
                name: NSWindow.didResignKeyNotification,
                object: window
            )
        }
    }
}

// MARK: - HostedSlotView

/// 将固定列宽与外层 `NSViewRepresentable` 捕获的 SwiftUI 环境完整透传至子 `SizeObservingHostingView`。
private struct HostedSlotView: View {
    /// 外层容器环境快照（覆盖 `appSettings`、`colorScheme`、`readOnlyDiffCache` 与 `defaultAppStorage` 等全部键）。
    let environment: EnvironmentValues

    /// 当前文档有效宽度，确保 `fittingSize` 按准确列宽折行与排版。
    let width: CGFloat

    /// 延迟构造子托管视图内容的闭包，在 `body` 内求值以保留 SwiftUI 对 `@Observable` 的依赖追踪。
    let makeContent: () -> AnyView

    /// 按固定列宽排版并将外层环境整体透传给子视图树。
    var body: some View {
        makeContent()
            .frame(width: width, alignment: .topLeading)
            .transformEnvironment(\.self) { target in
                target = environment
            }
    }
}
