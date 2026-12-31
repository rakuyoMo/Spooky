import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - ChangesetFileList

/// 变更集的滚动区域：上面是调用方给的头部，下面是逐个文件的行，文件行的点选、多选、方向键与选中底在各处一致。
///
/// 提交详情（含 Reflog）、储藏详情、比较视图（比较两个版本、Branches Review、Pull Request）与目录的文件历史共用。
/// 底层使用 AppKit `NSScrollView` 与 ``ChangesetDocumentView`` 统一管理高度记忆、三区挂载与原子滚动锚点补偿。
/// 单击选中一行，⇧ 单击从锚点连续选，⌘ 单击切换一行；滚动内容有键盘焦点时 ↑ ↓ 移动选中；
/// 右键点在选区里作用于整个选区，点在选区外只作用于被点的一行，选区不变。
struct ChangesetFileList<Header: View, Menu: View, Diff: View, FileBadge: View>: View {
    /// 文件，按显示的先后；连续选与方向键都按这个顺序。
    let files: [CommitFileChange]

    /// 文件行的选区。
    @Binding
    var selection: ChangesetFileSelection

    /// 展开的文件。
    @Binding
    var expandedPaths: Set<String>

    /// 文件行左右的边距：提交与储藏详情与头部对齐，比较视图贴着两边。
    var inset: CGFloat = 0

    /// 展开一个文件时调用，读取它的 Diff。
    let loadDiff: (String) -> Void

    /// 从文件行拖出的内容；不能拖动的列表为 nil。
    var drag: ((CommitFileChange) -> NSItemProvider)? = nil

    /// 变更集身份标识；切换提交、比较或储藏时重置高度记忆与滚动位置，同一身份的后台刷新保位。
    var scrollIdentity: AnyHashable? = nil

    /// 视口与预载区展开文件优先级变化时通知上层补丁调度器。
    var onPriorityChange: (([String], [String]) -> Void)? = nil

    /// 文件行上面、同在一个滚动区域里的内容。
    @ViewBuilder
    let header: () -> Header

    /// 文件行的右键菜单；参数是实际作用的文件，按显示的先后。
    @ViewBuilder
    let menu: ([CommitFileChange]) -> Menu

    /// 文件展开时显示的 Diff。
    @ViewBuilder
    let diff: (CommitFileChange) -> Diff

    /// 文件行右侧附带的额外标记（例如评审评论计数）。
    @ViewBuilder
    let badge: (CommitFileChange) -> FileBadge

    /// 由 AppKit 滚动容器承载头部与全部文件行。
    var body: some View {
        ChangesetScrollContainer(
            scrollIdentity: scrollIdentity,
            files: files,
            selection: $selection,
            expandedPaths: $expandedPaths,
            inset: inset,
            loadDiff: loadDiff,
            drag: drag,
            onPriorityChange: onPriorityChange,
            header: header,
            menu: menu,
            diff: diff,
            badge: badge
        )
    }

    /// 创建带文件行右侧标记的文件列表。
    init(
        files: [CommitFileChange],
        selection: Binding<ChangesetFileSelection>,
        expandedPaths: Binding<Set<String>>,
        inset: CGFloat = 0,
        loadDiff: @escaping (String) -> Void,
        drag: ((CommitFileChange) -> NSItemProvider)? = nil,
        scrollIdentity: AnyHashable? = nil,
        onPriorityChange: (([String], [String]) -> Void)? = nil,
        @ViewBuilder header: @escaping () -> Header,
        @ViewBuilder menu: @escaping ([CommitFileChange]) -> Menu,
        @ViewBuilder diff: @escaping (CommitFileChange) -> Diff,
        @ViewBuilder badge: @escaping (CommitFileChange) -> FileBadge
    ) {
        self.files = files
        _selection = selection
        _expandedPaths = expandedPaths
        self.inset = inset
        self.loadDiff = loadDiff
        self.drag = drag
        self.scrollIdentity = scrollIdentity
        self.onPriorityChange = onPriorityChange
        self.header = header
        self.menu = menu
        self.diff = diff
        self.badge = badge
    }
}

// MARK: - Convenience Init

extension ChangesetFileList where FileBadge == EmptyView {
    /// 不附带右侧标记的默认初始化器。
    init(
        files: [CommitFileChange],
        selection: Binding<ChangesetFileSelection>,
        expandedPaths: Binding<Set<String>>,
        inset: CGFloat = 0,
        loadDiff: @escaping (String) -> Void,
        drag: ((CommitFileChange) -> NSItemProvider)? = nil,
        scrollIdentity: AnyHashable? = nil,
        onPriorityChange: (([String], [String]) -> Void)? = nil,
        @ViewBuilder header: @escaping () -> Header,
        @ViewBuilder menu: @escaping ([CommitFileChange]) -> Menu,
        @ViewBuilder diff: @escaping (CommitFileChange) -> Diff
    ) {
        self.init(
            files: files,
            selection: selection,
            expandedPaths: expandedPaths,
            inset: inset,
            loadDiff: loadDiff,
            drag: drag,
            scrollIdentity: scrollIdentity,
            onPriorityChange: onPriorityChange,
            header: header,
            menu: menu,
            diff: diff,
            badge: { _ in EmptyView() }
        )
    }
}

// MARK: - ChangesetScrollContainer

/// 将 `ChangesetFileList` 桥接至原生 AppKit `ChangesetScrollView` 与 `ChangesetDocumentView`。
private struct ChangesetScrollContainer<Header: View, Menu: View, Diff: View, FileBadge: View>: NSViewRepresentable {
    /// 变更集身份标识。
    let scrollIdentity: AnyHashable?

    /// 变更文件列表。
    let files: [CommitFileChange]

    /// 文件行选区绑定。
    @Binding
    var selection: ChangesetFileSelection

    /// 文件展开路径集合绑定。
    @Binding
    var expandedPaths: Set<String>

    /// 文件行左右缩进。
    let inset: CGFloat

    /// 展开文件时触发补丁读取的回调。
    let loadDiff: (String) -> Void

    /// 可选文件拖出载荷构造器。
    let drag: ((CommitFileChange) -> NSItemProvider)?

    /// 视口与预载区优先级变更回调。
    let onPriorityChange: (([String], [String]) -> Void)?

    /// 变更集头部视图构造器。
    let header: () -> Header

    /// 文件行右键菜单构造器。
    let menu: ([CommitFileChange]) -> Menu

    /// 单文件展开补丁视图构造器。
    let diff: (CommitFileChange) -> Diff

    /// 文件行右侧徽标构造器。
    let badge: (CommitFileChange) -> FileBadge

    /// 创建无边框、透明底色、仅竖向滚动条的原生滚动容器并挂载翻转文档视图。
    func makeNSView(context _: Context) -> ChangesetScrollView {
        let scrollView = ChangesetScrollView()
        scrollView.drawsBackground = false
        scrollView.borderType = .noBorder
        scrollView.hasVerticalScroller = true
        scrollView.hasHorizontalScroller = false
        scrollView.autohidesScrollers = true
        scrollView.contentView.postsBoundsChangedNotifications = true
        scrollView.contentView.postsFrameChangedNotifications = true
        scrollView.documentView = ChangesetDocumentView()
        return scrollView
    }

    /// 将最新数据快照、SwiftUI 环境与交互回调同步到 `ChangesetDocumentView`。
    func updateNSView(_ scrollView: ChangesetScrollView, context: Context) {
        guard let documentView = scrollView.documentView as? ChangesetDocumentView else {
            return
        }

        let snapshot = self
        let selectionBinding = $selection

        let makeHeaderView: () -> AnyView = {
            AnyView(
                VStack(alignment: .leading, spacing: 0) {
                    snapshot.header()
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            )
        }

        let makeRowView: (CommitFileChange, NSColor?, Bool) -> AnyView = { [weak documentView] file, color, strong in
            snapshot.makeRowContent(
                file: file,
                selectionColor: color,
                emphasized: strong,
                documentView: documentView
            )
        }

        let configuration = ChangesetDocumentConfiguration(
            scrollIdentity: scrollIdentity,
            files: files,
            selection: selection,
            expandedPaths: expandedPaths,
            environment: context.environment,
            makeHeaderView: makeHeaderView,
            makeRowView: makeRowView,
            onSelectionChange: { updated in
                selectionBinding.wrappedValue = updated
            },
            onPriorityChange: onPriorityChange
        )

        documentView.apply(configuration)
    }

    /// 构造单个文件行的 SwiftUI 视图（含披露三角、点选、拖拽、右键菜单、展开 Diff 与底部分隔线）。
    private func makeRowContent(
        file: CommitFileChange,
        selectionColor: NSColor?,
        emphasized: Bool,
        documentView: ChangesetDocumentView?
    ) -> AnyView {
        let selected = selectionColor != nil
        let expandedBinding = $expandedPaths
        let loadDiff = loadDiff

        let isExpanded = Binding<Bool>(
            get: { expandedBinding.wrappedValue.contains(file.path) },
            set: { [weak documentView] nextValue in
                documentView?.noteExplicitToggle(path: file.path)

                if nextValue {
                    expandedBinding.wrappedValue.insert(file.path)
                    loadDiff(file.path)
                } else {
                    expandedBinding.wrappedValue.remove(file.path)
                }
            }
        )

        let affected: () -> [CommitFileChange] = {
            let paths = Set(selection.affected(clicked: file.path, order: files.map(\.path)))
            return files.filter { paths.contains($0.path) }
        }

        return AnyView(
            VStack(spacing: 0) {
                ChangesetFileRow(
                    isExpanded: isExpanded,
                    selection: selectionColor,
                    select: { [weak documentView] in
                        documentView?.handleUserRowClick(path: file.path)
                    },
                    drag: drag.map { provider in { provider(file) } }
                ) {
                    HStack(spacing: 6) {
                        CommitFileLabel(file: file, emphasized: selected && emphasized)

                        badge(file)
                    }
                } menu: {
                    menu(affected())
                } diff: {
                    diff(file)
                }

                Divider()
            }
            .padding(.horizontal, inset)
        )
    }
}
