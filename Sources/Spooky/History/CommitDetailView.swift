import SpookyMacAdapters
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
        if
            let path = history.selectedPath,
            history.filteredChanges.contains(where: { $0.path == path })
        {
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

    /// 鼠标是否在变更集详情上，决定操作按钮行是否显示。
    @State
    private var hovering = false

    /// 换选提交时结束比较，并向下游只读 Diff 视图注入会话级渲染缓存。
    var body: some View {
        content
            .environment(\.readOnlyDiffCache, session.readOnlyDiffCache)
            .onChange(of: history.selectedIDs) {
                if history === session.history { session.comparison.close() }
            }
            .onChange(of: history.filteredChanges.map(\.path)) {
                history.fileSelection = history.fileSelection.retaining(history.filteredChanges.map(\.path))
                history.reconcileSelectedPathWithFileSearch()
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
                    changeset(commit)
                        .onHover { hovering = $0 }
                }
            }
            .reloadsOnDiffPreferenceChange { history.reloadDiffs() }
            .onChange(of: session.engine.appSettings.defaultMergeDiffModeRaw) { history.loadChanges() }
            .task(id: commit.id) {
                // 详情总是校验所选提交的签名，结果与列表共用
                session.signatures.request(commit.id)
            }

        case .selection:
            if history.selectedIDs.count > 1 {
                HistoryMultipleSelectionView(session: session)
            } else if history.isLoading, history.rows.isEmpty {
                // 列表在读第一页，读完后才选中提交；这期间留空，不先显示没有选中
                Color.clear
            } else {
                EmptyStateView(title: AppLocalization.text("history.noSelection"), message: "", symbol: "doc.text")
            }
        }
    }

    /// 变更集：元信息、完整信息、操作按钮行、变更集摘要与逐个文件，文件按路径不分大小写排序；
    /// 文件行可以点选、右键与拖动，展开时才读取它的 Diff。
    ///
    /// - Parameter commit: 详情显示的提交。
    private func changeset(_ commit: HistoryCommit) -> some View {
        let scrollIdentity = "\(commit.id)\u{0}\(session.engine.appSettings.defaultMergeDiffModeRaw)"

        return ChangesetFileList(
            files: history.pathOrderedChanges,
            selection: $history.fileSelection,
            expandedPaths: $history.expandedPaths,
            inset: Self.contentInset,
            loadDiff: { history.loadDiff($0) },
            drag: { CommitFileDragging.provider($0, session: session) },
            scrollIdentity: scrollIdentity,
            onPriorityChange: { visible, overscan in
                history.updateDiffPriority(visible: visible, overscan: overscan)
            }
        ) {
            header(commit)
        } menu: { files in
            if let commit = history.selectedCommit {
                ChangesetFileMenu(session: session, files: files, commit: commit)
            }
        } diff: { file in
            CommitFileDiffView(history: history, themes: session.engine.themes, path: file.path)
        }
    }

    /// 文件行上面的内容：元信息、操作按钮行、提交说明、变更集摘要，以及变更集的读取进度与失败。
    ///
    /// - Parameter commit: 详情显示的提交。
    @ViewBuilder
    private func header(_ commit: HistoryCommit) -> some View {
        CommitMetadataView(
            commit: commit,
            signature: session.signatures.signatures[commit.id],
            references: history.decorations(of: commit.id),
            isHead: history.isHead(commit.id),
            signatures: session.signatures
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
            changes: history.filteredChanges,
            expanded: history.allItemsExpanded,
            toggle: { history.expandAll(!history.allItemsExpanded) }
        )
        .padding(.horizontal, Self.contentInset)

        if history.hasActiveFileSearch, !history.changes.isEmpty, history.filteredChanges.isEmpty {
            Text(AppLocalization.text("history.search.noFiles"))
                .font(.system(size: 13))
                .foregroundStyle(.secondary)
                .padding(.vertical, 10)
                .frame(maxWidth: .infinity)
        }

        Divider()
            .padding(.horizontal, Self.contentInset)

        if history.isLoadingChanges {
            ChangesetLoadingRow()
                .padding(.horizontal, Self.contentInset)
        }

        if let failure = history.changesFailure {
            FailureDetailsView(failure: failure) { history.loadChanges() }
                .padding(20)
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
