import SpookyMacAdapters
import SpookyServices
import SwiftUI

// MARK: - RevisionComparisonView

/// 两个版本的比较：40 pt 顶栏是两侧名字与 `Commits | Changeset` 切换，下面是目标独有的提交或两侧之间的改动。
struct RevisionComparisonView: View {
    /// 比较的读取状态。
    @Bindable
    var state: RevisionComparisonState

    /// 当前仓库会话，双击提交时打开它的详情。
    let session: RepositorySession

    /// 结束比较的入口；嵌在别的详情里、不能单独关闭时为空。
    var close: (() -> Void)? = nil

    /// 显示自带的顶栏；分支整理的详情用自己的头部时关掉。
    var showsHeader = true

    /// 代码评审线程列表；在 Pull Request 详情页传入。
    var reviewThreads: [PullRequestReviewThread] = []

    /// 所属的请求；在 Pull Request 详情页传入，用于解析评审卡片上下文与操作评论。
    var pullRequest: PullRequest? = nil

    /// 当前 Diff 展示模式，决定评论内联在差异块下方还是汇总在文件顶部。
    @AppStorage(DiffViewMode.preferenceKey)
    private var diffViewMode = DiffViewMode.unified

    /// 读取失败时在内容上方显示诊断；两侧还没定下来时显示读取中。
    var body: some View {
        VStack(spacing: 0) {
            if showsHeader {
                header
                Divider()
            }

            if let failure = state.failure {
                FailureDetailsView(failure: failure)
                    .padding(20)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }

            if !state.isActive {
                // 分支整理在算分叉点、请求在核对源分支提交时，比较的两侧还没定下来
                LoadingStateView()
            } else if state.showsChangeset {
                changeset
                    .reloadsOnDiffPreferenceChange { state.reloadDiffs() }
            } else {
                commitList
            }
        }
        .environment(\.readOnlyDiffCache, session.readOnlyDiffCache)
    }

    /// 顶栏：基准 → 目标、视图切换与关闭按钮；窄时标题从中间截断，分段控件的占位最窄让到 141 pt，控件本身仍按文字宽度画出。
    private var header: some View {
        HStack(spacing: 8) {
            Text((state.base?.title ?? "") + " → " + (state.target?.title ?? ""))
                .font(.system(size: 13, design: .monospaced))
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.middle)
                .textSelection(.enabled)
                .layoutPriority(1)

            Spacer(minLength: 8)

            Picker("", selection: $state.showsChangeset) {
                Text(AppLocalization.text("compare.commits")).tag(false)
                Text(AppLocalization.text("history.changeset")).tag(true)
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .frame(minWidth: 141, maxWidth: 180)
            .accessibilityLabel(AppLocalization.text("compare.view"))

            if let close {
                Button(action: close) {
                    Image(systemName: "xmark")
                }
                .buttonStyle(.borderless)
                .accessibilityLabel(AppLocalization.text("compare.close"))
            }
        }
        .padding(.horizontal, 20)
        .frame(height: 40)
        .background(.bar)
    }

    /// 目标独有的提交，滚到最后一行时续载；单击选中，双击打开提交详情。第一页读出之前显示读取中。
    private var commitList: some View {
        VStack(spacing: 0) {
            if !state.searchConditions.isEmpty {
                HistorySearchPanel(host: state)
            }

            if state.commits.isEmpty, state.isLoadingCommits {
                LoadingStateView()
            } else if state.commits.isEmpty {
                EmptyStateView(title: AppLocalization.text("history.empty"), message: "", symbol: "clock")
            } else {
                List(selection: $state.selectedCommitIDs) {
                    ForEach(state.commits) { commit in
                        ComparisonCommitRow(commit: commit)
                            .tag(commit.id)
                            .contentShape(Rectangle())
                            .onDoubleClick { session.showCommit(commit) }
                            .onAppear {
                                if commit.id == state.commits.last?.id, state.hasMoreCommits {
                                    state.loadCommits()
                                }
                            }
                    }
                }
                .listStyle(.inset)
                .alternatingRowBackgrounds(.disabled)
            }
        }
    }

    /// 改动摘要、全部展开 / 收起与逐个文件；文件行可以点选与右键，展开时才读取补丁。
    private var changeset: some View {
        let commentCounts = fileReviewCommentCounts(for: state.filteredChanges)

        return ChangesetFileList(
            files: state.filteredChanges,
            selection: $state.fileSelection,
            expandedPaths: $state.expandedPaths,
            loadDiff: { state.loadDiff($0) },
            scrollIdentity: state.sessionIdentity,
            onPriorityChange: { visible, overscan in
                state.updateDiffPriority(visible: visible, overscan: overscan)
            }
        ) {
            ChangesetSummaryBar(
                changes: state.filteredChanges,
                expanded: state.allItemsExpanded,
                toggle: { state.expandAll(!state.allItemsExpanded) }
            )

            if state.hasActiveFileSearch, !state.changes.isEmpty, state.filteredChanges.isEmpty {
                Text(AppLocalization.text("history.search.noFiles"))
                    .font(.system(size: 13))
                    .foregroundStyle(.secondary)
                    .padding(.vertical, 10)
                    .frame(maxWidth: .infinity)
            }

            if state.isLoadingChanges {
                ProgressView(AppLocalization.text("history.loadingChanges"))
                    .controlSize(.small)
                    .padding(20)
            }
        } menu: { files in
            menu(for: files)
        } diff: { file in
            fileDiff(file)
        } badge: { file in
            fileReviewBadge(count: commentCounts[file.path] ?? 0)
        }
        .onChange(of: state.filteredChanges.map(\.path)) {
            state.fileSelection = state.fileSelection.retaining(state.filteredChanges.map(\.path))
        }
    }

    /// 文件的右键菜单：用比较工具比较文件在两侧的版本；单个文件时先有复制路径两项，标题写仓库内的完整路径，多个文件时标题写数量。
    ///
    /// - Parameter files: 实际作用的文件，按显示的先后。
    @ViewBuilder
    private func menu(for files: [CommitFileChange]) -> some View {
        let single = files.count == 1 ? files.first : nil

        if let single {
            ForEach(ChangesetFileMenu.copyActions(session: session, paths: [single.path])) { action in
                Button(action.title, action: action.perform)
            }
        }

        if let base = state.base, let target = state.target {
            if single != nil {
                Divider()
            }

            Button(
                single.map { AppLocalization.text("externalTool.openDiffAt", $0.path, target.title) }
                    ?? AppLocalization.text("externalTool.openDiffItemsAt", files.count, target.title)
            ) {
                session.openDiffTool(
                    files.map { ComparedFile(path: $0.path, originalPath: $0.originalPath) },
                    left: .commit(base.id),
                    right: .commit(target.id),
                    names: (base.title, target.title)
                )
            }
        }
    }

    /// 文件补丁的失败、读取中与已读取三种状态，并按需内联代码评审线程卡片。
    @ViewBuilder
    private func fileDiff(_ file: CommitFileChange) -> some View {
        let path = file.path

        if let failure = state.diffFailures[path] {
            FailureDetailsView(failure: failure) { state.loadDiff(path) }
                .padding(20)
                .frame(maxWidth: .infinity, alignment: .leading)
        } else if let result = state.diffs[path], let source = state.diffSource(path: path) {
            let fileThreads = threads(for: file)

            if let pullRequest, !fileThreads.isEmpty {
                let anchored = anchorThreads(in: result.diff, threads: fileThreads)
                let hunkLookup = Dictionary(
                    anchored.hunkThreads.map { ($0.hunkID, $0.threads) },
                    uniquingKeysWith: { first, _ in first }
                )

                ReadOnlyFileDiffView(
                    result: result,
                    source: source,
                    themes: session.engine.themes,
                    reviewCommentsHeader: anchored.headerThreads.isEmpty
                        ? nil
                        : {
                            reviewThreadStack(anchored.headerThreads, request: pullRequest, showsDiffSnippet: true)
                        },
                    hunkOverlay: diffViewMode == .unified
                        ? { hunk in
                            let inlineThreads = hunkLookup[hunk.id] ?? []

                            return inlineThreads.isEmpty
                                ? AnyView(EmptyView())
                                : reviewThreadStack(inlineThreads, request: pullRequest, showsDiffSnippet: false)
                        }
                        : nil
                ) {
                    state.loadDiff(path, showLarge: true)
                }
            } else {
                ReadOnlyFileDiffView(result: result, source: source, themes: session.engine.themes) {
                    state.loadDiff(path, showLarge: true)
                }
            }
        } else {
            ChangesetDiffLoadingView()
        }
    }
}

// MARK: - Review Threads

extension RevisionComparisonView {
    /// 委托 Rust 按文件路径或重命名前路径筛选归属该文件的代码评审线程。
    static func matchingThreads(
        for file: CommitFileChange,
        in reviewThreads: [PullRequestReviewThread]
    ) -> [PullRequestReviewThread] {
        HeadlessPullRequestConversationEngine.matchingThreads(
            forPath: file.path,
            originalPath: file.originalPath,
            in: reviewThreads
        )
    }

    /// 委托 Rust 返回落在指定差异块行号范围内的代码评审线程。
    static func threadsMatching(
        hunk: DiffHunk,
        in threads: [PullRequestReviewThread]
    ) -> [PullRequestReviewThread] {
        HeadlessPullRequestConversationEngine.anchorThreadsToHunks(
            hunks: [hunk],
            threads: threads,
            isUnified: true
        )
        .hunkThreads
        .first?
        .threads ?? []
    }

    /// 批量委托 Rust 计算变更集各文件上的评审评论总数，避免主线程 O(F × T) 线性扫描。
    private func fileReviewCommentCounts(for files: [CommitFileChange]) -> [String: Int] {
        guard pullRequest != nil, !reviewThreads.isEmpty, !files.isEmpty else {
            return [:]
        }

        return HeadlessPullRequestConversationEngine.fileReviewCommentCounts(
            files: files,
            reviewThreads: reviewThreads
        )
    }

    /// 文件行右侧展示的评审评论数量徽标。
    @ViewBuilder
    private func fileReviewBadge(count: Int) -> some View {
        if count > 0 {
            let tooltip = count == 1
                ? AppLocalization.text("pullRequests.review.commentsCount.one")
                : AppLocalization.text("pullRequests.review.commentsCount", count)

            HStack(spacing: 3) {
                Image(systemName: "bubble.left")
                    .font(.system(size: 10))

                Text("\(count)")
                    .font(.system(size: 11))
            }
            .foregroundStyle(.secondary)
            .padding(.trailing, 4)
            .help(tooltip)
            .accessibilityLabel(tooltip)
        }
    }

    /// 按文件路径或重命名前路径筛选归属该文件的代码评审线程。
    private func threads(for file: CommitFileChange) -> [PullRequestReviewThread] {
        guard pullRequest != nil else {
            return []
        }

        return Self.matchingThreads(for: file, in: reviewThreads)
    }

    /// 委托 Rust 将文件评审线程一次性划分为文件头线程与各补丁块内联线程。
    private func anchorThreads(
        in diff: RepositoryDiff?,
        threads: [PullRequestReviewThread]
    ) -> HeadlessAnchoredReviewThreads {
        let hunks = (diff?.files ?? []).flatMap(\.hunks)

        return HeadlessPullRequestConversationEngine.anchorThreadsToHunks(
            hunks: hunks,
            threads: threads,
            isUnified: diffViewMode == .unified
        )
    }

    /// 渲染一组垂直排列的代码评审线程卡片。
    private func reviewThreadStack(
        _ threads: [PullRequestReviewThread],
        request: PullRequest,
        showsDiffSnippet: Bool
    ) -> AnyView {
        AnyView(
            VStack(alignment: .leading, spacing: 0) {
                ForEach(threads) { thread in
                    PullRequestReviewThreadRow(
                        session: session,
                        request: request,
                        thread: thread,
                        showsDiffSnippet: showsDiffSnippet && !thread.location.isFileLevel,
                        contentPadding: EdgeInsets(top: 8, leading: 12, bottom: 8, trailing: 12)
                    )
                }
            }
        )
    }
}

// MARK: - ComparisonCommitRow

/// 比较里的一个提交：头像、作者与日期，下行是短哈希与标题。
private struct ComparisonCommitRow: View {
    /// 提交元信息。
    let commit: HistoryCommit

    /// 日期与历史的提交行一样跟随 Settings → General 的日期格式。
    @AppStorage(CommitDateFormat.key)
    private var dateFormat = CommitDateFormat.absolute

    /// 两行文字与 34 pt 头像。
    var body: some View {
        HStack(spacing: 8) {
            InitialsAvatar(name: commit.author, email: commit.authorEmail, size: 34)

            VStack(alignment: .leading, spacing: 2) {
                HStack {
                    Text(commit.author)
                        .lineLimit(1)

                    Spacer(minLength: 4)

                    Text(dateFormat.string(from: commit.commitDate))
                        .lineLimit(1)
                }
                .foregroundStyle(.secondary)

                HStack(spacing: 8) {
                    Text(commit.shortID)
                        .font(.system(size: 12, design: .monospaced))
                        .foregroundStyle(.secondary)

                    Text(commit.subject)
                        .lineLimit(1)
                }
            }
        }
        .font(.system(size: 12))
        .padding(.vertical, 4)
        .frame(maxWidth: .infinity, alignment: .leading)
        .help(commit.id + "\n" + commit.subject)
        .accessibilityElement(children: .combine)
    }
}
