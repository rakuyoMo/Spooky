import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - ChangesetFileList

/// 变更集的滚动区域：上面是调用方给的头部，下面是逐个文件的行，文件行的点选、多选、方向键与选中底在各处一致。
///
/// 提交详情（含 Reflog）、储藏详情、比较视图（比较两个版本、Branches Review、Pull Request）与目录的文件历史共用。
/// 单击选中一行，⇧ 单击从锚点连续选，⌘ 单击切换一行；滚动内容有键盘焦点时 ↑ ↓ 移动选中；
/// 右键点在选区里作用于整个选区，点在选区外只作用于被点的一行，选区不变。
struct ChangesetFileList<Header: View, Menu: View, Diff: View, FileBadge: View>: View {
    /// 可见文件只服务于键盘移动，不参与视图排版；用引用存储避免滚动回调写回列表状态。
    private final class VisibleFiles {
        /// 当前完整露出的文件路径。
        var paths = Set<String>()
    }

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

    /// 滚动内容有键盘焦点时，↑ ↓ 移动文件的选中。
    @FocusState
    private var focused: Bool

    /// 窗口是否在前，决定文件行选中底的颜色。
    @Environment(\.appearsActive)
    private var appearsActive

    /// 完整露在滚动区域里的文件行，键盘移动选中时据此判断要不要滚动。
    @State
    private var visibleFiles = VisibleFiles()

    /// 头部与文件行在同一个惰性排版的滚动内容里。
    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                content(proxy: proxy)
            }
        }
    }

    /// 创建带文件行右侧标记的文件列表。
    init(
        files: [CommitFileChange],
        selection: Binding<ChangesetFileSelection>,
        expandedPaths: Binding<Set<String>>,
        inset: CGFloat = 0,
        loadDiff: @escaping (String) -> Void,
        drag: ((CommitFileChange) -> NSItemProvider)? = nil,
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
        self.header = header
        self.menu = menu
        self.diff = diff
        self.badge = badge
    }

    /// 滚动内容：头部与逐个文件行，整块接收键盘焦点。
    ///
    /// - Parameter proxy: 键盘移动选中后把新选中的文件行滚到可见处。
    private func content(proxy: ScrollViewProxy) -> some View {
        // 焦点在这里读出：文件行是 `LazyVStack` 惰性排出的，只在行里读时，焦点变化不会让已排出的行重画
        let emphasized = appearsActive && focused

        let selectionColor = NSColor.listSelection(
            emphasized: emphasized,
            key: appearsActive,
            background: .windowBackgroundColor
        )

        return LazyVStack(alignment: .leading, spacing: 0) {
            header()

            ForEach(files) { file in
                VStack(spacing: 0) {
                    row(file, selectionColor: selectionColor, emphasized: emphasized)
                    Divider()
                }
                .padding(.horizontal, inset)
            }
        }
        .focusable()
        .focused($focused)
        .focusEffectDisabled()
        .onKeyPress(keys: [.upArrow, .downArrow], phases: [.down, .repeat]) { press in
            move(press, proxy: proxy)
        }
    }

    /// 单个文件行，展开时才读取它的 Diff；整行都能点选与右键，能拖动的列表整行都能拖出。
    ///
    /// - Parameters:
    ///   - file: 变更文件。
    ///   - selectionColor: 选中时垫在文件行下面的颜色。
    ///   - emphasized: 选中底是强调色，选中行的路径改为白色。
    private func row(_ file: CommitFileChange, selectionColor: NSColor, emphasized: Bool) -> some View {
        let selected = selection.paths.contains(file.path)

        return ChangesetFileRow(
            isExpanded: Binding(
                get: { expandedPaths.contains(file.path) },
                set: {
                    if $0 {
                        expandedPaths.insert(file.path)
                        loadDiff(file.path)
                    } else {
                        expandedPaths.remove(file.path)
                    }
                }
            ),
            selection: selected ? selectionColor : nil,
            select: { click(file.path) },
            drag: drag.map { provider in { provider(file) } }
        ) {
            HStack(spacing: 6) {
                CommitFileLabel(file: file, emphasized: selected && emphasized)

                badge(file)
            }
            .onScrollVisibilityChange(threshold: 1) { visible in
                if visible {
                    visibleFiles.paths.insert(file.path)
                } else {
                    visibleFiles.paths.remove(file.path)
                }
            }
        } menu: {
            menu(affectedFiles(file))
        } diff: {
            diff(file)
        }
    }

    /// 右键这一行时实际作用的文件：点在选区里是整个选区，点在选区外只是这一行，选区不变。
    private func affectedFiles(_ file: CommitFileChange) -> [CommitFileChange] {
        let paths = Set(selection.affected(clicked: file.path, order: files.map(\.path)))

        return files.filter { paths.contains($0.path) }
    }

    /// 点选一个文件行：按住 ⇧ 连续选，按住 ⌘ 切换这一行；键盘焦点随之交给文件行所在的滚动内容。
    private func click(_ path: String) {
        let modifiers = NSEvent.modifierFlags

        selection.click(
            path,
            extending: modifiers.contains(.shift),
            toggling: modifiers.contains(.command),
            order: files.map(\.path)
        )

        focused = true
    }

    /// ↑ ↓ 把文件的选中移到上一行或下一行，按住 ⇧ 从锚点连续选；没有文件时交给别处处理。
    ///
    /// 移到的行没有完整露出时，滚到刚好露出：向上移贴着上边，向下移贴着下边。
    private func move(_ press: KeyPress, proxy: ScrollViewProxy) -> KeyPress.Result {
        guard !files.isEmpty else {
            return .ignored
        }

        let movingDown = press.key == .downArrow

        selection.move(
            by: movingDown ? 1 : -1,
            extending: press.modifiers.contains(.shift),
            order: files.map(\.path)
        )

        let target = selection.scrollTarget(
            movingDown: movingDown,
            visible: visibleFiles.paths,
            expanded: expandedPaths
        )

        if let target {
            proxy.scrollTo(target.path, anchor: target.alignsTop ? .top : .bottom)
        }

        return .handled
    }
}

// MARK: - Convenience Init

extension ChangesetFileList where FileBadge == EmptyView {
    /// 不附带右侧标记的默认初始化器，保持既有调用方无需改动。
    init(
        files: [CommitFileChange],
        selection: Binding<ChangesetFileSelection>,
        expandedPaths: Binding<Set<String>>,
        inset: CGFloat = 0,
        loadDiff: @escaping (String) -> Void,
        drag: ((CommitFileChange) -> NSItemProvider)? = nil,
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
            header: header,
            menu: menu,
            diff: diff,
            badge: { _ in EmptyView() }
        )
    }
}
