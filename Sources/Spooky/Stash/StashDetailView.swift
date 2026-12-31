import SpookyMacAdapters
import SwiftUI

// MARK: - StashDetailView

/// 储藏视图右栏：单选时与提交详情同一版式，显示储藏提交的元信息、操作条、说明与变更集或文件树；多选时只提供删除。
struct StashDetailView: View {
    /// 当前仓库会话。
    let session: RepositorySession

    /// 显示储藏提交的文件树；否则显示变更集。
    @State
    private var showsTree = false

    /// 文件树的逐层读取状态。
    @State
    private var tree = CommitTreeState()

    /// 鼠标是否在变更集详情上，决定操作条是否显示。
    @State
    private var hovering = false

    /// 单选、多选与未选三种状态，并向下游只读 Diff 视图注入会话级渲染缓存。
    var body: some View {
        let stashes = session.stashes

        Group {
            if let stash = stashes.selectedStash {
                detail(stash)
            } else if stashes.selectedIDs.count > 1 {
                EmptyStateView(
                    title: AppLocalization.text("stash.multiple", stashes.selectedIDs.count),
                    message: "",
                    symbol: "tray.2"
                ) {
                    EmptyStateButton(AppLocalization.text("stash.deleteButton")) {
                        session.deleteStashes(stashes.selectedStashes)
                    }
                    .disabled(!session.canDelete(stashes.selectedStashes))
                }
            } else {
                EmptyStateView(title: AppLocalization.text("stash.noSelection"), message: "", symbol: "tray")
            }
        }
        .environment(\.readOnlyDiffCache, session.readOnlyDiffCache)
    }
}

// MARK: - Layout

extension StashDetailView {
    /// 单选的详情：储藏提交与变更文件读出后显示头部与内容，读取失败时是可重试的失败，读出之前显示读取中。
    @ViewBuilder
    private func detail(_ stash: StashEntry) -> some View {
        let stashes = session.stashes

        if let commit = stashes.commit {
            VStack(spacing: 0) {
                CommitDetailBar(commit: commit, showsTree: $showsTree)
                Divider()

                if showsTree {
                    CommitTreeView(tree: tree, session: session, commit: commit)
                } else {
                    changeset(stash, commit: commit)
                        .onHover { hovering = $0 }
                        .reloadsOnDiffPreferenceChange { stashes.reloadDiffs() }
                }
            }
        } else if let failure = stashes.changesFailure {
            FailureDetailsView(failure: failure) { stashes.loadChanges() }
                .padding(20)
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        } else {
            LoadingStateView()
        }
    }

    /// 变更集：头部与逐个文件，左右边距与提交详情相同；文件行可以点选与右键，可以拖到工作区，只应用这个文件，展开时才读取 Diff。
    ///
    /// - Parameters:
    ///   - stash: 详情显示的储藏。
    ///   - commit: 储藏提交的元信息。
    private func changeset(_ stash: StashEntry, commit: HistoryCommit) -> some View {
        let stashes = session.stashes

        return ChangesetFileList(
            files: stashes.changes.map(\.file),
            selection: Bindable(stashes).fileSelection,
            expandedPaths: Bindable(stashes).expandedPaths,
            inset: CommitDetailView.contentInset,
            loadDiff: { stashes.loadDiff($0) },
            drag: { dragProvider($0, in: stash) },
            scrollIdentity: stash.selectionID,
            onPriorityChange: { visible, overscan in
                stashes.updateDiffPriority(visible: visible, overscan: overscan)
            }
        ) {
            header(stash, commit: commit)
        } menu: { files in
            menu(for: files, in: stash)
        } diff: { file in
            StashFileDiffView(stashes: stashes, path: file.path, themes: session.engine.themes)
        }
    }

    /// 文件行上面的内容：元信息、压在分隔线上的操作条、说明原文与变更集摘要。
    ///
    /// - Parameters:
    ///   - stash: 详情显示的储藏。
    ///   - commit: 储藏提交的元信息。
    @ViewBuilder
    private func header(_ stash: StashEntry, commit: HistoryCommit) -> some View {
        let stashes = session.stashes
        let inset = CommitDetailView.contentInset

        CommitMetadataView(
            commit: commit,
            signature: nil,
            references: [.stash(objectID: stash.id)],
            isHead: false,
            signatures: session.signatures
        )

        ZStack {
            Divider()

            CommitActionRow(session: session, stash: stash, hovering: hovering)
                .padding(.horizontal, inset)
        }

        // 说明写 Git 存下的原文，包括 “On <分支>: ” 前缀
        Text(commit.message)
            .font(.system(size: 13))
            .lineSpacing(3)
            .textSelection(.enabled)
            .padding(.horizontal, 3)
            .padding(.vertical, 8)
            .padding(.trailing, 20)
            .padding(.horizontal, inset)

        ChangesetSummaryBar(
            changes: stashes.changes.map(\.file),
            expanded: stashes.allItemsExpanded,
            toggle: { stashes.expandAll(!stashes.allItemsExpanded) }
        )
        .padding(.horizontal, inset)

        Divider()
            .padding(.horizontal, inset)
    }

    /// 文件的右键菜单：用比较工具比较文件与储藏的基准；单个文件时标题写文件名，多个文件时写数量。
    ///
    /// - Parameters:
    ///   - files: 实际作用的文件，按显示的先后。
    ///   - stash: 详情显示的储藏。
    private func menu(for files: [CommitFileChange], in stash: StashEntry) -> some View {
        let paths = Set(files.map(\.path))
        let changes = session.stashes.changes.filter { paths.contains($0.id) }
        let revision = String(stash.id.prefix(8))

        let title =
            if files.count == 1, let file = files.first {
                AppLocalization.text("externalTool.openDiffAt", RepositorySession.fileName(file.path), revision)
            } else {
                AppLocalization.text("externalTool.openDiffItemsAt", files.count, revision)
            }

        return Button(title) {
            session.openDiffTool(for: stash, changes: changes)
        }
    }

    /// 储藏文件的拖动载荷：储藏选择标识与文件路径。
    private func dragProvider(_ file: CommitFileChange, in stash: StashEntry) -> NSItemProvider {
        guard let repository = session.repository else {
            return NSItemProvider()
        }

        return RepositoryDragPayload(
            repository: repository,
            kind: .stashFile,
            reference: stash.selectionID.dragReference,
            path: file.path
        )
        .provider()
    }
}

// MARK: - StashFileDiffView

/// 单文件的只读补丁：读取失败、读取中与已读取的补丁各有明确状态，补丁复用只读 Diff 视图。
private struct StashFileDiffView: View {
    /// 当前储藏的读取状态。
    let stashes: RepositoryStashState

    /// 展开的文件路径。
    let path: String

    /// 主题跟随仓库窗口的外观。
    let themes: ThemeStore

    /// 失败可重试，补丁读取完成前显示进度。
    var body: some View {
        if let failure = stashes.diffFailures[path] {
            FailureDetailsView(failure: failure) { stashes.loadDiff(path) }
                .padding(20)
                .frame(maxWidth: .infinity, alignment: .leading)
        } else if let result = stashes.diffs[path], let source = stashes.diffSource(path: path) {
            ReadOnlyFileDiffView(result: result, source: source, themes: themes) {
                stashes.loadDiff(path, showLarge: true)
            }
        } else {
            ChangesetDiffLoadingView()
        }
    }
}
