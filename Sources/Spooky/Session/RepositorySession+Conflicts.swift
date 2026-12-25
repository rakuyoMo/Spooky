import Foundation
import SpookyMacAdapters
import SpookyServices

// MARK: - Conflicts

extension RepositorySession {
    /// 这次操作中已经解决的冲突文件：上下文里的 resolve-undo 记录，加上刚解决、上下文还没重读到的文件；没有进行中的操作时为空。
    var resolvedConflictPaths: Set<String> {
        _ = engineStateRevision
        return engineHandle.resolvedConflictPaths
    }

    /// 进行中的操作里已经解决的冲突数：已经解决、当前不再是冲突的文件。
    var resolvedConflictCount: Int {
        _ = engineStateRevision
        return engineHandle.resolvedConflictCount
    }

    /// 只看冲突时列表保留的文件：当前未解决的冲突与这次操作已经解决的冲突。
    ///
    /// 没有进行中的操作，或这次操作从没有出现过冲突时为 nil：横幅里的开关不可用，列表也不按它过滤。
    var conflictPaths: Set<String>? {
        _ = engineStateRevision
        return engineHandle.conflictPaths
    }

    /// 我方的结构化来源标识：变基时是被变基到的提交，其余是当前 HEAD。
    var oursLabel: ConflictSideLabel {
        _ = engineStateRevision
        _ = history.snapshot
        return engineHandle.oursLabel(references: history.snapshot?.references ?? [])
    }

    /// 对方的结构化来源标识；没有进行中的操作时，冲突来自应用补丁或储藏。
    var theirsLabel: ConflictSideLabel {
        _ = engineStateRevision
        _ = history.snapshot
        return engineHandle.theirsLabel(references: history.snapshot?.references ?? [])
    }

    /// 工作区没有任何改动：暂存、未暂存、冲突与未跟踪的文件都算改动；还没读到状态时不算空。
    var isWorkingCopyClean: Bool {
        _ = engineStateRevision
        return engineHandle.isWorkingCopyClean
    }

    /// 提交或继续会建空提交：有进行中的操作、不在 edit 步，工作区没有任何改动。
    var commitsEmpty: Bool {
        _ = engineStateRevision
        return engineHandle.commitsEmpty
    }

    /// 提交区的主按钮继续序列：变基与摘取、反转的序列；停在 edit 上时提交当前修订，合并与单个提交的操作用 Commit 收尾。
    var continuesSequence: Bool {
        _ = engineStateRevision
        return engineHandle.continuesSequence
    }

    /// 显示提交区：进行中的操作还有未解决冲突或交互式变基尚未开始时隐藏。
    ///
    /// 储藏恢复这类没有进行中操作的冲突照常显示，由提交的可用性拒绝带着冲突提交。
    var showsCommitArea: Bool {
        _ = engineStateRevision
        return engineHandle.showsCommitArea
    }

    /// 横幅提供 Skip：序列里这一步没有任何改动、不在 edit 步，且变基已经开始处理提交。
    var offersSkip: Bool {
        _ = engineStateRevision
        return engineHandle.offersSkip
    }

    /// 读取冲突向导显示的三方原文与工作区文件。
    func conflictContents(of entry: StatusEntry) async throws -> ConflictContents {
        guard let runner else {
            throw CancellationError()
        }

        return try await WorkingCopyOperations(runner: runner).conflictContents(of: entry)
    }

    /// 冲突两侧版本所在的提交：我方是 HEAD，对方按进行中的操作取；没有提交来源或读取失败的一侧为 nil。
    ///
    /// 应用补丁或储藏、压缩合并的对方没有提交来源。
    func conflictCommits() async -> (ours: HistoryCommit?, theirs: HistoryCommit?) {
        guard let runner else {
            return (nil, nil)
        }

        let history = RepositoryHistory(runner: runner)

        /// 一个提交的信息；读取失败时卡片只是少了下栏，不另外报告。
        func commit(_ id: String?) async -> HistoryCommit? {
            guard let id else {
                return nil
            }

            return try? await history.page(roots: [id], limit: 1).commits.first
        }

        let ours = await commit(status?.branch.oid)
        let theirs = await commit(context?.progress?.theirsCommit)

        return (ours, theirs)
    }

    /// 所选文件中有可以恢复到指定版本的冲突；重新生成冲突也适用于已经标记解决的文件。
    func canRestoreConflicts(_ entries: [StatusEntry], to version: ConflictVersion) -> Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        _ = history.snapshot

        var hasUnmergedOrResolved = false
        var hasOurs = false
        var hasTheirs = false
        var hasBase = false
        let resolved = version == .unmerged ? resolvedConflictPaths : []

        for entry in entries {
            switch version {
            case .unmerged:
                if entry.kind == .conflicted || resolved.contains(entry.path) {
                    hasUnmergedOrResolved = true
                }

            case .ours:
                if entry.conflict?.ours != nil {
                    hasOurs = true
                }

            case .theirs:
                if entry.conflict?.theirs != nil {
                    hasTheirs = true
                }

            case .base:
                if entry.conflict?.base != nil {
                    hasBase = true
                }
            }

            if
                (version == .unmerged && hasUnmergedOrResolved)
                || (version == .ours && hasOurs)
                || (version == .theirs && hasTheirs)
                || (version == .base && hasBase)
            {
                break
            }
        }

        return engineHandle.canRestoreConflictFlags(
            hasUnmergedOrResolved: hasUnmergedOrResolved,
            hasOurs: hasOurs,
            hasTheirs: hasTheirs,
            hasBase: hasBase,
            to: version
        )
    }

    /// 恢复冲突版本直接执行，不经确认：只改工作区，索引里的冲突保持不变。
    ///
    /// - Parameters:
    ///   - entries: 要恢复的文件。
    ///   - version: 恢复到的版本。
    ///   - names: 作用对象的名称列表，用于在中断报告中说明恢复的对象范围。
    func restoreConflicts(_ entries: [StatusEntry], to version: ConflictVersion, names: [String] = []) {
        guard canRestoreConflicts(entries, to: version) else { return }

        let restore: ConflictRestoreKind =
            switch version {
            case .unmerged: .unmerged(itemName: names.first, count: names.count)
            case .ours: .version(oursLabel)
            case .theirs: .version(theirsLabel)
            case .base: .ancestor
            }

        performGit(
            { runner, _ in
                try await WorkingCopyOperations(runner: runner).restoreConflicts(entries, to: version)
            },
            operation: .workingCopy(.restoreConflict(restore)),
            recordsActivity: false,
            available: { $0.canRestoreConflicts(entries, to: version) }
        )
    }
}

// MARK: - Helpers

extension RepositorySession {
    /// 状态里未解决的冲突文件；还没有状态时为空。
    static func conflictedPaths(in status: WorkingCopyStatus?) -> Set<String> {
        Set(status?.entries.filter { $0.kind == .conflicted }.map(\.path) ?? [])
    }
}
