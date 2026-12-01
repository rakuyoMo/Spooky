import SpookyKit
import SwiftUI

// MARK: - CommitPageDiffView

/// 整页提交的右侧只展示当前选择文件的补丁。
struct CommitPageDiffView: View {
    /// 与左侧列表共享选择。
    let history: RepositoryHistoryState

    /// 主题跟随仓库窗口的外观。
    let themes: ThemeStore

    /// 未选择文件时保持明确的空状态。
    var body: some View {
        if let path = history.selectedPath {
            ScrollView {
                CommitFileDiffView(history: history, themes: themes, path: path, presentation: .standalone)
            }
            .reloadsOnDiffPreferenceChange { history.reloadDiffs() }
        } else {
            EmptyStateView(title: AppLocalization.text("detail.empty.title"), message: "", symbol: "doc")
        }
    }
}

// MARK: - CommitDetailView

/// 历史右侧的详情：单选时是提交的一体滚动详情或文件树，多选时是选中数与比较入口，比较两个版本时是比较视图。
struct CommitDetailView: View {
    /// 头部与提交说明所在容器的左右边距。
    static let contentInset: CGFloat = 20

    /// 当前提交和文件读取状态。
    @Bindable
    var history: RepositoryHistoryState

    /// 文件右键菜单打开文件视图，并把文件恢复到工作区或导出。
    let session: RepositorySession

    /// 文件树的逐层读取状态。
    @State
    private var tree = CommitTreeState()

    /// 合并提交的 Diff 方式改变时重读变更集。
    @AppStorage(MergeDiffMode.preferenceKey)
    private var mergeMode = MergeDiffMode.firstParent.rawValue

    /// 鼠标是否在变更集详情上，决定操作按钮行是否显示。
    @State
    private var hovering = false

    /// 变更文件行所在的滚动内容有键盘焦点时，↑ ↓ 移动文件的选中。
    @FocusState
    private var filesFocused: Bool

    /// 窗口是否在前，决定文件行选中底的颜色。
    @Environment(\.appearsActive)
    private var appearsActive

    /// 完整露在滚动区域里的文件行，键盘移动选中时据此判断要不要滚动。
    @State
    private var visibleFiles: Set<String> = []

    /// 换选提交时结束比较。
    var body: some View {
        content
            .onChange(of: history.selectedIDs) {
                if history === session.history { session.comparison.close() }
            }
    }

    /// 按比较、单选、多选与未选中依次选择内容。
    @ViewBuilder
    private var content: some View {
        switch session.commitDetailContent(for: history) {
        case .comparison(let comparison):
            RevisionComparisonView(state: comparison, session: session) { comparison.close() }

        case .commit(let commit):
            VStack(spacing: 0) {
                CommitDetailBar(commit: commit, showsTree: $history.showsTree)
                Divider()

                if history.showsTree {
                    CommitTreeView(tree: tree, session: session, commit: commit)
                } else {
                    ScrollViewReader { proxy in
                        ScrollView {
                            scrollContent(commit, proxy: proxy)
                        }
                    }
                    .onHover { hovering = $0 }
                }
            }
            .reloadsOnDiffPreferenceChange { history.reloadDiffs() }
            .onChange(of: mergeMode) { history.loadChanges() }
            .task(id: commit.id) {
                // 详情总是校验所选提交的签名，结果与列表共用
                if let runner = session.runner {
                    session.signatures.request(commit.id, runner: runner)
                }
            }

        case .selection:
            if history.selectedIDs.count > 1 {
                HistoryMultipleSelectionView(session: session)
            } else {
                EmptyStateView(title: AppLocalization.text("history.noSelection"), message: "", symbol: "doc.text")
            }
        }
    }

    /// 文件行选中底的颜色：滚动内容有焦点且窗口在前时是强调色。
    private var fileSelectionColor: NSColor {
        .listSelection(
            emphasized: appearsActive && filesFocused,
            key: appearsActive,
            background: .windowBackgroundColor
        )
    }

    /// 滚动区域的内容：元信息、完整信息、操作按钮行、变更集摘要与逐个文件的 Diff。
    ///
    /// - Parameters:
    ///   - commit: 详情显示的提交。
    ///   - proxy: 键盘移动选中后把新选中的文件行滚到可见处。
    private func scrollContent(_ commit: HistoryCommit, proxy: ScrollViewProxy) -> some View {
        // 焦点在这里读出：文件行是 `LazyVStack` 惰性排出的，只在行里读时，焦点变化不会让已排出的行重画
        let selectionColor = fileSelectionColor
        let emphasized = appearsActive && filesFocused

        return LazyVStack(alignment: .leading, spacing: 0) {
            CommitMetadataView(
                commit: commit,
                signature: session.signatures.signatures[commit.id],
                references: history.decorations(of: commit.id),
                isHead: history.isHead(commit.id),
                runner: session.runner
            )

            actionDivider(commit)

            // 提交说明的文字容器横向 3、纵向 8，右侧另留 20，放在与头部相同的详情容器里
            Text(commit.message)
                .font(.system(size: 13))
                .lineSpacing(3)
                .textSelection(.enabled)
                .padding(.horizontal, 3)
                .padding(.vertical, 8)
                .padding(.trailing, 20)
                .padding(.horizontal, Self.contentInset)

            // 提交说明与 Expand All 一行之间不画分隔线，这一行下方画一条，隔开第一个文件行；
            // 这一行与文件行都放在与头部相同的左右边距里
            ChangesetSummaryBar(
                changes: history.changes,
                expanded: history.allItemsExpanded,
                toggle: { history.expandAll(!history.allItemsExpanded) }
            )
            .padding(.horizontal, Self.contentInset)

            Divider()
                .padding(.horizontal, Self.contentInset)

            changeRows(selectionColor: selectionColor, emphasized: emphasized)
        }
        .focusable()
        .focused($filesFocused)
        .focusEffectDisabled()
        .onKeyPress(keys: [.upArrow, .downArrow], phases: [.down, .repeat]) { press in
            moveFileSelection(press, proxy: proxy)
        }
    }

    /// 头部与提交说明之间的分隔线，操作条在左右缩进后的区域里居中压在这条线上，始终占着位置；
    /// 在看 HEAD 分支时有 Rollback 与 Revert，其它范围与 Reflog 的详情只有 Diff Tool。
    ///
    /// - Parameter commit: 详情显示的提交。
    private func actionDivider(_ commit: HistoryCommit) -> some View {
        ZStack {
            Divider()

            CommitActionRow(
                session: session,
                commit: commit,
                rewrites: history === session.history && session.isViewingHead,
                hovering: hovering
            )
            .padding(.horizontal, Self.contentInset)
        }
    }

    /// 变更集的读取进度、失败与逐个文件；文件按路径不分大小写排序，读取进度与文件行放在与头部相同的左右边距里。
    ///
    /// - Parameters:
    ///   - selectionColor: 文件行选中底的颜色。
    ///   - emphasized: 选中底是强调色，选中行的路径改为白色。
    @ViewBuilder
    private func changeRows(selectionColor: NSColor, emphasized: Bool) -> some View {
        if history.isLoadingChanges {
            ChangesetLoadingRow()
                .padding(.horizontal, Self.contentInset)
        }

        if let failure = history.changesFailure {
            FailureDetailsView(failure: failure) { history.loadChanges() }
                .padding(20)
        }

        ForEach(history.pathOrderedChanges) { file in
            VStack(spacing: 0) {
                fileSection(file, selectionColor: selectionColor, emphasized: emphasized)
                Divider()
            }
            .padding(.horizontal, Self.contentInset)
        }
    }

    /// 单个变更文件，展开时才读取它的 Diff；整行都能点选、右键与拖动。
    ///
    /// - Parameters:
    ///   - file: 变更文件。
    ///   - selectionColor: 选中时垫在文件行下面的颜色。
    ///   - emphasized: 选中底是强调色。
    private func fileSection(
        _ file: CommitFileChange,
        selectionColor: NSColor,
        emphasized: Bool
    ) -> some View {
        let selected = history.fileSelection.paths.contains(file.path)

        return ChangesetFileRow(
            isExpanded: Binding(
                get: { history.expandedPaths.contains(file.path) },
                set: {
                    if $0 {
                        history.expandedPaths.insert(file.path)
                        history.loadDiff(file.path)
                    } else {
                        history.expandedPaths.remove(file.path)
                    }
                }
            ),
            selection: selected ? selectionColor : nil,
            select: { clickFile(file.path) },
            drag: { CommitFileDragging.provider(file, session: session) }
        ) {
            CommitFileLabel(file: file, emphasized: selected && emphasized)
                .onScrollVisibilityChange(threshold: 1) { visible in
                    if visible {
                        visibleFiles.insert(file.path)
                    } else {
                        visibleFiles.remove(file.path)
                    }
                }
        } menu: {
            if let commit = history.selectedCommit {
                ChangesetFileMenu(session: session, files: affectedFiles(file), commit: commit)
            }
        } diff: {
            CommitFileDiffView(history: history, themes: session.engine.themes, path: file.path)
        }
    }

    /// 右键这一行时实际作用的文件：点在选区里是整个选区，点在选区外只是这一行，选区不变。
    private func affectedFiles(_ file: CommitFileChange) -> [CommitFileChange] {
        let changes = history.pathOrderedChanges
        let paths = Set(history.fileSelection.affected(clicked: file.path, order: changes.map(\.path)))

        return changes.filter { paths.contains($0.path) }
    }

    /// 点选一个文件行：按住 ⇧ 连续选，按住 ⌘ 切换这一行；键盘焦点随之交给变更文件所在的滚动内容。
    private func clickFile(_ path: String) {
        let modifiers = NSEvent.modifierFlags

        history.fileSelection.click(
            path,
            extending: modifiers.contains(.shift),
            toggling: modifiers.contains(.command),
            order: history.pathOrderedChanges.map(\.path)
        )

        filesFocused = true
    }

    /// ↑ ↓ 把文件的选中移到上一行或下一行，按住 ⇧ 从锚点连续选；没有变更文件时交给别处处理。
    ///
    /// 移到的行没有完整露出时，滚到刚好露出：向上移贴着上边，向下移贴着下边。
    private func moveFileSelection(_ press: KeyPress, proxy: ScrollViewProxy) -> KeyPress.Result {
        guard !history.changes.isEmpty else {
            return .ignored
        }

        let movingDown = press.key == .downArrow

        history.fileSelection.move(
            by: movingDown ? 1 : -1,
            extending: press.modifiers.contains(.shift),
            order: history.pathOrderedChanges.map(\.path)
        )

        let target = history.fileSelection.scrollTarget(
            movingDown: movingDown,
            visible: visibleFiles,
            expanded: history.expandedPaths
        )

        if let target {
            proxy.scrollTo(target.path, anchor: target.alignsTop ? .top : .bottom)
        }

        return .handled
    }
}

// MARK: - ChangesetLoadingRow

/// 变更集读取中的一行：32 pt 高，转圈距左 3 pt，其后是 Loading Changeset…，都用不可用控件的文字色。
private struct ChangesetLoadingRow: View {
    /// 与文件行三角右侧的一栏对齐，从 20 pt 起。
    var body: some View {
        HStack(spacing: 6) {
            ProgressView()
                .controlSize(.small)
                .frame(width: 16, height: 16)

            Text(AppLocalization.text("history.loadingChanges"))
                .font(.system(size: 13))
                .lineLimit(1)
                .truncationMode(.tail)

            Spacer(minLength: 0)
        }
        .foregroundStyle(Color(nsColor: .disabledControlTextColor))
        .padding(.leading, 23)
        .padding(.trailing, 3)
        .frame(height: 32)
    }
}

// MARK: - CommitFileLabel

/// 文件状态与重命名路径在提交详情、版本比较与目录的文件历史中保持一致。
struct CommitFileLabel: View {
    /// 当前文件变更。
    let file: CommitFileChange

    /// 行已选中且选中底是强调色；此时路径改为白色，状态图标不变。
    var emphasized = false

    /// 16 × 16 的状态图标距左 3 pt，与路径隔 8 pt；路径平时用二级文字色。
    var body: some View {
        HStack(spacing: 8) {
            FileChangeStatusView(code: file.status)

            Text(file.originalPath.map { $0 + " → " + file.path } ?? file.path)
                .foregroundStyle(Color(nsColor: emphasized ? .white : .secondaryLabelColor))
                .lineLimit(1)
                .truncationMode(.middle)

            Spacer(minLength: 0)
        }
        .padding(.leading, 3)
        .font(.system(size: 11))
    }
}

// MARK: - CommitFileDiffView

/// 单文件历史 Diff：读取失败、读取中与已读取的补丁各有明确状态，补丁复用只读 Diff 视图。
struct CommitFileDiffView: View {
    /// 当前提交的加载状态。
    let history: RepositoryHistoryState

    /// 主题跟随仓库窗口的外观。
    let themes: ThemeStore

    /// 已选择或展开的文件路径。
    let path: String

    /// 独立文件与变更集内嵌的滚动方式。
    var presentation = DiffPresentation.embedded

    /// 失败可重试，补丁读取完成前显示进度。
    var body: some View {
        if let failure = history.diffFailures[path] {
            FailureDetailsView(failure: failure) { history.loadDiff(path) }
                .padding(20)
                .frame(maxWidth: .infinity, alignment: .leading)
        } else if let result = history.diffs[path], let source = history.diffSource(path: path) {
            ReadOnlyFileDiffView(result: result, source: source, presentation: presentation, themes: themes) {
                history.loadDiff(path, showLarge: true)
            }
        } else {
            ChangesetDiffLoadingView()
        }
    }
}
