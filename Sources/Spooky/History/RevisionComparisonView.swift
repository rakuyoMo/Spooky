import SpookyMacAdapters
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
        .background(LinearGradient.repositoryBar)
        .background(WindowTheme.current.panel)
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
        ChangesetFileList(
            files: state.filteredChanges,
            selection: $state.fileSelection,
            expandedPaths: $state.expandedPaths,
            loadDiff: { state.loadDiff($0) }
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
            fileDiff(file.path)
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

    /// 文件补丁的失败、读取中与已读取三种状态。
    @ViewBuilder
    private func fileDiff(_ path: String) -> some View {
        if let failure = state.diffFailures[path] {
            FailureDetailsView(failure: failure) { state.loadDiff(path) }
                .padding(20)
                .frame(maxWidth: .infinity, alignment: .leading)
        } else if let result = state.diffs[path], let source = state.diffSource(path: path) {
            ReadOnlyFileDiffView(result: result, source: source, themes: session.engine.themes) {
                state.loadDiff(path, showLarge: true)
            }
        } else {
            ChangesetDiffLoadingView()
        }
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
