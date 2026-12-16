import Foundation

// MARK: - View State

extension RepositorySession {
    /// 当前仓库的视图状态，切换仓库时存入窗口缓存。
    func captureViewState() -> RepositoryViewState {
        RepositoryViewState(
            // 文件视图、远端视图、子模块视图与工作树视图的目标不随仓库保存，切回时显示历史
            activeView: [.fileHistory, .fileContent, .remote, .submodule, .worktree].contains(activeView)
                ? .history
                : activeView,
            selectedID: selectedID,
            selectedIDs: selectedIDs,
            diffSide: diffSide,
            commitSubject: commitSubject,
            commitBody: commitBody,
            amend: amend,
            originalDraft: originalDraft,
            historyReferences: history.selectedReferences,
            historyCommits: history.selectedIDs
        )
    }

    /// 切回仓库时恢复视图状态；数据随后重新读取，失效的选区由刷新结果过滤。
    ///
    /// 请求不随仓库的刷新读取：恢复到请求视图时在这里读。
    func restore(_ state: RepositoryViewState) {
        activeView = state.activeView
        commitSubject = state.commitSubject
        commitBody = state.commitBody
        amend = state.amend
        originalDraft = state.originalDraft
        selectedIDs = state.selectedIDs

        // 先恢复选中行再恢复暂存侧，选中行的变更回调会重置暂存侧。
        selectedID = state.selectedID
        diffSide = state.diffSide
        history.restore(references: state.historyReferences, commits: state.historyCommits)

        if activeView == .pullRequests {
            reloadPullRequests()
        }
    }

    /// 取消各视图的读取并清掉当前仓库的选区、挂载与内容状态。
    func closeRepositoryViews() {
        // 在分离引擎句柄前清掉选区与视图任务，避免旧仓库的结果流入下一个视图
        diffSelections.setScope(nil, side: diffSide)
        diffSelectionAppearance = nil
        history.close()
        stashes.close()
        submodules.close()
        worktrees.close()
        mounts.reset()
        pullRequests.close()
        reflog.close()
        fileHistory.close()
        fileContent.close()
        clearSignatures()
        comparison.close()
        branchesReview.close()
    }
}
