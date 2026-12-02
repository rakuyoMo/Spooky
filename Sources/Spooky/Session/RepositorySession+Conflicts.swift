import Foundation
import SpookyMacAdapters

// MARK: - Conflicts

extension RepositorySession {
    /// 这次操作中已经解决的冲突文件：上下文里的 resolve-undo 记录，加上刚解决、上下文还没重读到的文件；没有进行中的操作时为空。
    var resolvedConflictPaths: Set<String> {
        context?.progress.map { $0.resolvedPaths.union(pendingResolvedPaths) } ?? []
    }

    /// 进行中的操作里已经解决的冲突数：已经解决、当前不再是冲突的文件。
    var resolvedConflictCount: Int {
        resolvedConflictPaths.subtracting(Self.conflictedPaths(in: status)).count
    }

    /// 只看冲突时列表保留的文件：当前未解决的冲突与这次操作已经解决的冲突。
    ///
    /// 没有进行中的操作，或这次操作从没有出现过冲突时为 nil：横幅里的开关不可用，列表也不按它过滤。
    var conflictPaths: Set<String>? {
        guard context?.progress != nil else {
            return nil
        }

        let paths = resolvedConflictPaths.union(Self.conflictedPaths(in: status))

        return paths.isEmpty ? nil : paths
    }

    /// 我方的结构化来源标识：变基时是被变基到的提交，其余是当前 HEAD。
    var oursLabel: ConflictSideLabel {
        sideLabel(of: context?.progress?.ours ?? status?.branch.oid)
    }

    /// 对方的结构化来源标识；没有进行中的操作时，冲突来自应用补丁或储藏。
    var theirsLabel: ConflictSideLabel {
        guard let progress = context?.progress else {
            return .applied
        }

        // 变基的对方是正在变基的分支，分支名比 orig-head 指向的提交更准确
        if let branch = progress.branch {
            let short = branch.hasPrefix("refs/heads/") ? String(branch.dropFirst("refs/heads/".count)) : branch
            return .named(short)
        }

        return sideLabel(of: progress.theirs)
    }

    /// 工作区没有任何改动：暂存、未暂存、冲突与未跟踪的文件都算改动；还没读到状态时不算空。
    var isWorkingCopyClean: Bool {
        guard let entries = status?.entries else {
            return false
        }

        return !entries.contains { [.tracked, .conflicted, .untracked].contains($0.kind) }
    }

    /// 提交或继续会建空提交：有进行中的操作、不在 edit 步，工作区没有任何改动。
    var commitsEmpty: Bool {
        guard let progress = context?.progress else {
            return false
        }

        return !progress.stopsForEdit && isWorkingCopyClean
    }

    /// 提交区的主按钮继续序列：变基与摘取、反转的序列；停在 edit 上时提交当前修订，合并与单个提交的操作用 Commit 收尾。
    var continuesSequence: Bool {
        guard let progress = context?.progress else {
            return false
        }

        return progress.isSequence && !progress.stopsForEdit
    }

    /// 显示提交区：进行中的操作还有未解决冲突或交互式变基尚未开始时隐藏。
    ///
    /// 储藏恢复这类没有进行中操作的冲突照常显示，由提交的可用性拒绝带着冲突提交。
    var showsCommitArea: Bool {
        guard let progress = context?.progress else {
            return true
        }

        return conflictCount == 0 && !progress.isPendingInteractive
    }

    /// 横幅提供 Skip：序列里这一步没有任何改动、不在 edit 步，且变基已经开始处理提交。
    var offersSkip: Bool {
        guard let progress = context?.progress else {
            return false
        }

        return progress.isSequence
            && isWorkingCopyClean
            && !progress.stopsForEdit
            && !progress.isPendingInteractive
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
        guard canWrite else {
            return false
        }

        let resolved = resolvedConflictPaths

        return entries.contains { entry in
            switch version {
            case .unmerged: entry.kind == .conflicted || resolved.contains(entry.path)
            case .ours: entry.conflict?.ours != nil
            case .theirs: entry.conflict?.theirs != nil
            case .base: entry.conflict?.base != nil
            }
        }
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

// MARK: - Private

extension RepositorySession {
    /// 提交的结构化显示标识：当前分支、指向它的本地分支、远端分支或标签，都没有时用短哈希；无 HEAD 时为 `.noHead`。
    private func sideLabel(of commit: String?) -> ConflictSideLabel {
        guard let commit else {
            return .noHead
        }

        if commit == status?.branch.oid, let head = status?.branch.head {
            return .named(head)
        }

        let references = history.snapshot?.references.filter { $0.objectID == commit && $0.symbolicTarget == nil } ?? []

        let preferred = references.first(where: \.isLocal)
            ?? references.first(where: \.isRemote)
            ?? references.first { $0.id.hasPrefix("refs/tags/") }

        return .named(preferred?.name ?? String(commit.prefix(8)))
    }
}
