import SpookyMacAdapters
import SwiftUI

// MARK: - FileHistoryDirectoryView

/// 目录历史按真实文件展示全部改动，每项使用自己的只读补丁来源；文件行的点选、右键与展开和提交详情的变更集一致。
struct FileHistoryDirectoryView: View {
    /// 动作与可用性所属的仓库会话。
    let session: RepositorySession

    /// 当前目录详情的读取状态。
    @Bindable
    var state: FileHistoryDirectoryState

    /// 自带滚动，展开的补丁出现在视口里时才开始读取；换提交时整块重建。
    var body: some View {
        let identity = state.identity

        ChangesetFileList(
            files: state.files,
            selection: $state.fileSelection,
            expandedPaths: $state.expandedPaths,
            loadDiff: { state.load($0) },
            scrollIdentity: identity
        ) {
            EmptyView()
        } menu: { files in
            menu(for: files)
        } diff: { file in
            // 补丁区的外层固定不变，读取中换成补丁时不算一次出现与消失
            VStack(spacing: 0) {
                fileContent(file)
            }
            .onAppear { state.setVisible(file.path, visible: true, identity: identity) }
            .onDisappear { state.setVisible(file.path, visible: false, identity: identity) }
        }
        .id(identity)
        .environment(\.readOnlyDiffCache, session.readOnlyDiffCache)
    }

    /// 文件的右键菜单，与提交详情的变更集相同；作用的文件里有读不出内容的，查看与导出不可用。
    ///
    /// - Parameter files: 实际作用的文件，按显示的先后。
    @ViewBuilder
    private func menu(for files: [CommitFileChange]) -> some View {
        if let commit = state.commit {
            ChangesetFileMenu(
                session: session,
                files: files,
                commit: commit,
                contentEnabled: files.allSatisfy { session.canReadFileHistory(state.targets[$0.path]) }
            )
        }
    }

    /// 单文件失败不隐藏其它结果，Show Diff 与 Retry 只替换这一项。
    @ViewBuilder
    private func fileContent(_ file: CommitFileChange) -> some View {
        if let failure = state.failures[file.path] {
            FailureDetailsView(failure: failure) { state.load(file.path, retry: true) }
                .padding(20)
        } else if let result = state.diffs[file.path], let source = state.source(for: file) {
            ReadOnlyFileDiffView(result: result, source: source, themes: session.engine.themes) {
                state.load(file.path, showLarge: true)
            }
            .id(state.requests[file.path])
        } else {
            ProgressView(AppLocalization.text("working.loadingDiff"))
                .controlSize(.small)
                .padding(20)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}
