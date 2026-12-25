import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Commit Details, Diff & File Search

extension HeadlessHistoryStateEngine {
    /// 按变更集内存筛选规则返回可见文件列表。
    public var filteredChanges: [CommitFileChange] {
        ffi.filteredChanges().map(CommitFileChange.init(ffi:))
    }

    /// 按路径不区分大小写排序（相同时按 UTF-8 字节序）返回右侧详情可见文件列表。
    public var pathOrderedChanges: [CommitFileChange] {
        ffi.pathOrderedChanges().map(CommitFileChange.init(ffi:))
    }

    /// 仅当前可见变更集的每个文件均处于展开状态时返回 `true`。
    public var allItemsExpanded: Bool {
        ffi.allItemsExpanded()
    }

    /// 更新已选提交完整哈希集合；集合变化时清除旧变更集并返回 `true`。
    @discardableResult
    public func setSelectedIDs(_ ids: Set<String>) -> Bool {
        // swiftformat:disable:next acronyms
        ffi.setSelectedIds(ids: Array(ids))
    }

    /// 只显示一个给定的提交（用于 Reflog 右栏复用）。
    @discardableResult
    public func showCommit(_ commit: HistoryCommit?) -> Bool {
        ffi.showCommit(commit: commit?.ffiValue)
    }

    /// 设置是否显示提交文件树分段。
    public func setShowsTree(_ shows: Bool) {
        ffi.setShowsTree(shows: shows)
    }

    /// 设置是否显示整页提交详情；打开时自动选中首个可见文件并返回路径。
    public func setShowsCommitPage(_ shows: Bool) -> String? {
        ffi.setShowsCommitPage(shows: shows)
    }

    /// 更新已展开文件路径集合。
    public func setExpandedPaths(_ paths: Set<String>) {
        ffi.setExpandedPaths(paths: Array(paths))
    }

    /// 更新整页详情当前选中的文件路径。
    public func setSelectedPath(_ path: String?) {
        ffi.setSelectedPath(path: path)
    }

    /// 直接写入当前变更集文件列表（供测试与外部同步使用）。
    public func setChanges(_ changes: [CommitFileChange]) {
        ffi.setChanges(changes: changes.map(\.ffiValue))
    }

    /// 更新变更集内存文件搜索范围与关键词。
    public func setFileSearch(kind: HeadlessHistoryFileSearchKind?, text: String) {
        ffi.setFileSearch(kind: kind?.ffiValue, text: text)
    }

    /// 清空变更集内存文件搜索范围与关键词。
    public func clearFileSearch() {
        ffi.clearFileSearch()
    }

    /// 整页详情打开或变更集读完时选中首个可见文件。
    public func selectFirstPageFile() -> String? {
        ffi.selectFirstPageFile()
    }

    /// 搜索隐藏当前整页详情选中的文件时清除选择。
    public func reconcileSelectedPathWithFileSearch() -> (changed: Bool, selectedPath: String?) {
        let raw = ffi.reconcileSelectedPathWithFileSearch()
        return (raw.changed, raw.selectedPath)
    }

    /// 全部展开或收起当前可见变更集。
    public func expandAll(_ expanded: Bool) -> (expandedPaths: Set<String>, pathsToLoad: [String]) {
        let raw = ffi.expandAll(expanded: expanded)
        return (Set(raw.expandedPaths), raw.pathsToLoad)
    }

    /// 为当前单选提交里的指定文件构造纯值补丁描述符。
    public func diffDescriptor(path: String) -> CommitFileDiffDescriptor? {
        guard let raw = ffi.diffDescriptor(path: path) else {
            return nil
        }

        return CommitFileDiffDescriptor(
            // swiftformat:disable:next acronyms
            commit: raw.commitId,
            file: CommitFileChange(ffi: raw.file),
            mergeMode: MergeDiffMode(ffi: raw.mergeMode)
        )
    }

    /// 同步准备从头读取当前单选提交的变更集。
    public func prepareLoadChanges() -> HeadlessHistoryChangesTicket? {
        ffi.prepareLoadChanges().map(HeadlessHistoryChangesTicket.init(ffi:))
    }

    /// 同步准备在后台静默重读同一提交的变更集。
    public func prepareReloadChanges() -> HeadlessHistoryChangesTicket? {
        ffi.prepareReloadChanges().map(HeadlessHistoryChangesTicket.init(ffi:))
    }

    /// 在后台线程读取提交变更集，不持锁修改状态机。
    package func prepareChangesRead(
        runner: FfiGitRunner,
        ticket: HeadlessHistoryChangesTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedHistoryChanges {
        do {
            let raw = try await ffi.prepareChangesRead(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedHistoryChanges(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步提交变更集读取结果。
    public func commitChangesRead(
        ticket: HeadlessHistoryChangesTicket,
        prepared: HeadlessPreparedHistoryChanges,
        cancelled: Bool
    ) -> HeadlessHistoryChangesOutcome {
        let raw = ffi.commitChangesRead(
            ticket: ticket.ffi,
            prepared: prepared.ffi,
            cancelled: cancelled
        )

        return HeadlessHistoryChangesOutcome(
            applied: raw.applied,
            refreshing: raw.refreshing,
            changesModified: raw.changesModified,
            changes: raw.changes.map(CommitFileChange.init(ffi:)),
            expandedPathsModified: raw.expandedPathsModified,
            expandedPaths: Set(raw.expandedPaths),
            selectedPathChanged: raw.selectedPathChanged,
            selectedPath: raw.selectedPath,
            diffsPruned: raw.diffsPruned,
            diffFailuresPruned: raw.diffFailuresPruned,
            autoExpandPaths: raw.autoExpandPaths,
            refreshDiffTargets: raw.refreshDiffTargets.map {
                HeadlessHistoryRefreshDiffTarget(path: $0.path, showLarge: $0.showLarge)
            }
        )
    }

    /// 在主线程同步处理变更集读取失败或取消；返回是否应向界面报告错误。
    public func failChangesRead(ticket: HeadlessHistoryChangesTicket, cancelled: Bool) -> Bool {
        ffi.failChangesRead(ticket: ticket.ffi, cancelled: cancelled)
    }

    /// 异步执行提交变更集读取。
    package func executeLoadChanges(
        runner: FfiGitRunner,
        ticket: HeadlessHistoryChangesTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessHistoryChangesOutcome {
        do {
            let raw = try await ffi.executeLoadChanges(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessHistoryChangesOutcome(
                applied: raw.applied,
                refreshing: raw.refreshing,
                changesModified: raw.changesModified,
                changes: raw.changes.map(CommitFileChange.init(ffi:)),
                expandedPathsModified: raw.expandedPathsModified,
                expandedPaths: Set(raw.expandedPaths),
                selectedPathChanged: raw.selectedPathChanged,
                selectedPath: raw.selectedPath,
                diffsPruned: raw.diffsPruned,
                diffFailuresPruned: raw.diffFailuresPruned,
                autoExpandPaths: raw.autoExpandPaths,
                refreshDiffTargets: raw.refreshDiffTargets.map {
                    HeadlessHistoryRefreshDiffTarget(path: $0.path, showLarge: $0.showLarge)
                }
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 递增 `diffGeneration`、取消在途单文件 Diff 任务并清空已读补丁。
    public func reloadDiffs() -> [String] {
        ffi.reloadDiffs()
    }

    /// 同步申请单文件补丁加载票据。
    public func prepareLoadDiff(
        path: String,
        showLarge: Bool = false,
        refreshing: Bool = false
    ) -> HeadlessHistoryDiffTicket? {
        ffi.prepareLoadDiff(path: path, showLarge: showLarge, refreshing: refreshing)
            .map(HeadlessHistoryDiffTicket.init(ffi:))
    }

    /// 在后台线程读取单文件补丁，不持锁修改状态机。
    package func prepareDiffRead(
        runner: FfiGitRunner,
        ticket: HeadlessHistoryDiffTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedHistoryDiff {
        do {
            let raw = try await ffi.prepareDiffRead(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedHistoryDiff(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步提交单文件补丁读取结果。
    public func commitDiffRead(
        ticket: HeadlessHistoryDiffTicket,
        prepared: HeadlessPreparedHistoryDiff,
        cancelled: Bool
    ) throws -> HeadlessHistoryDiffOutcome {
        do {
            let raw = try ffi.commitDiffRead(
                ticket: ticket.ffi,
                prepared: prepared.ffi,
                cancelled: cancelled
            )

            return HeadlessHistoryDiffOutcome(
                applied: raw.applied,
                refreshing: raw.refreshing,
                diffModified: raw.diffModified,
                diff: raw.diff.map(CommitDiff.init(ffi:)),
                failureCleared: raw.failureCleared,
                loadingRemoved: raw.loadingRemoved
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步处理单文件补丁读取失败或取消。
    public func failDiffRead(
        ticket: HeadlessHistoryDiffTicket,
        cancelled: Bool
    ) -> HeadlessHistoryDiffFailOutcome {
        let raw = ffi.failDiffRead(ticket: ticket.ffi, cancelled: cancelled)

        return HeadlessHistoryDiffFailOutcome(
            applied: raw.applied,
            shouldReport: raw.shouldReport,
            loadingRemoved: raw.loadingRemoved
        )
    }

    /// 异步执行单文件补丁读取。
    package func executeLoadDiff(
        runner: FfiGitRunner,
        ticket: HeadlessHistoryDiffTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessHistoryDiffOutcome {
        do {
            let raw = try await ffi.executeLoadDiff(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessHistoryDiffOutcome(
                applied: raw.applied,
                refreshing: raw.refreshing,
                diffModified: raw.diffModified,
                diff: raw.diff.map(CommitDiff.init(ffi:)),
                failureCleared: raw.failureCleared,
                loadingRemoved: raw.loadingRemoved
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }
}
