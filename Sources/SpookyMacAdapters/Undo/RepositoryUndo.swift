import Foundation
import SpookyDomain

// MARK: - RepositoryUndo

/// 撤销与重做的命令层：记下仓库状态，并在核对现状后把仓库恢复成另一份记录。
///
/// 快照建在仓库所在的机器上（`write-tree`、`stash create` 只写对象库），调用方只保存哈希。
public struct RepositoryUndo: Sendable {
    /// 共享的本机或服务器执行器。
    public let runner: GitRunner

    /// 创建撤销服务。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 记下当前状态；有进行中的操作或未解决的冲突时拒绝，这时的状态不能安全恢复。
    public func capture() async throws -> RepositoryState {
        // 四项读取互不依赖，并发执行
        async let loadedStatus = runner.status()
        async let loadedReferences = runner.run([
            "for-each-ref", RepositoryState.referenceFormat, "refs/heads", "refs/tags", "refs/stash",
        ])
        async let loadedFiles = WorkingCopyOperations(runner: runner).stateFiles(OperationProgress.stateFiles)
        async let loadedSettings = branchSettings()

        let status = try await loadedStatus
        let parsed = try RepositoryState.parseReferences(await loadedReferences)
        let files = try await loadedFiles
        let settings = try await loadedSettings

        guard OperationProgress(files: files, head: status.branch.oid) == nil else {
            throw RepositoryUndoError.operationInProgress
        }

        guard !status.entries.contains(where: { $0.kind == .conflicted }) else {
            throw RepositoryUndoError.unresolvedConflicts
        }

        let stashes = parsed.hasStash ? try await stashList() : []
        let index = try await objectID(["write-tree"])

        // 只有已跟踪文件在工作区里还有未暂存的改动时，工作区才与索引不同
        let dirty = status.entries.contains { $0.kind == .tracked && $0.unstaged != nil }

        return RepositoryState(
            headBranch: status.branch.head.map { "refs/heads/" + $0 },
            head: status.branch.oid,
            references: parsed.references,
            peeledReferences: parsed.peeled,
            branchSettings: settings,
            stashes: stashes,
            index: index,
            worktree: dirty ? try await worktreeTree(index: index) : index,
            entries: status.entries
        )
    }

    /// 把仓库从 `expected` 恢复成 `target`：先完整核对现状仍是 `expected`，不一致时不做任何改动。
    ///
    /// 操作移进废纸篓的文件不靠快照恢复：撤销时从废纸篓移回原处，重做时重新移进废纸篓，新的位置记进当前的 ``TrashLog``。
    ///
    /// - Parameters:
    ///   - target: 要回到的状态。
    ///   - expected: 记录时仓库应处的状态，即撤销时的操作后状态、重做时的操作前状态。
    ///   - message: 写进引用日志的说明。
    ///   - puttingBack: 撤销时要从废纸篓移回原处的项。
    ///   - trashing: 重做时要重新移进废纸篓的项，取它们原来的位置。
    public func restore(
        _ target: RepositoryState,
        expecting expected: RepositoryState,
        message: String,
        puttingBack: [TrashedItem] = [],
        trashing: [TrashedItem] = []
    ) async throws {
        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)

            let current = try await service.capture()

            guard current == expected else {
                throw RepositoryUndoError.repositoryChanged
            }

            let plan = try await service.plan(from: current, to: target, trashed: puttingBack + trashing)
            try await service.checkHiddenChanges()

            // 废纸篓里的文件先移回原处，要重新移进废纸篓的先移走，其余文件再按快照恢复
            let files = RepositoryFiles(runner: runner)

            do {
                try await files.putBack(puttingBack)
            } catch RepositoryFileError.trashedItemsUnavailable {
                throw RepositoryUndoError.trashedItemsUnavailable
            }

            try await files.moveToTrash(trashing.map(\.path))

            // 文件最容易失败，先恢复；引用、分支配置与储藏随后更新
            try await service.restoreFiles(target, plan: plan)
            try await service.restoreReferences(from: current, to: target, message: message)
            try await service.restoreBranchSettings(from: current.branchSettings, to: target.branchSettings)
            try await service.restoreStashes(from: current, to: target)
        }
    }

    /// 只判断能否从 `current` 恢复到 `target`，不改动仓库；未跟踪文件找不回内容时返回 false。
    ///
    /// - Parameter trashed: 操作移进废纸篓的项；它们从废纸篓移回，不需要快照里的内容。
    public func canRestore(
        _ target: RepositoryState,
        from current: RepositoryState,
        trashed: [TrashedItem] = []
    ) async throws -> Bool {
        do {
            _ = try await plan(from: current, to: target, trashed: trashed)
            return true
        } catch RepositoryUndoError.untrackedFiles {
            return false
        }
    }
}

// MARK: - Stashing

extension RepositoryUndo {
    /// 先把已跟踪文件的本地改动储藏起来，再恢复成 `target`；新储藏留在储藏列表的最前面。撤销重置时使用。
    ///
    /// 储藏前仓库必须仍是 `expected`；储藏后按储藏后的状态核对，恢复时保留新储藏。
    ///
    /// - Parameters:
    ///   - target: 要恢复成的状态。
    ///   - expected: 储藏前仓库应有的状态。
    ///   - message: 写进 reflog 的说明。
    ///   - stashMessage: 储藏说明。
    public func restore(
        _ target: RepositoryState,
        expecting expected: RepositoryState,
        message: String,
        stashing stashMessage: String
    ) async throws {
        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)

            guard try await service.capture() == expected else {
                throw RepositoryUndoError.repositoryChanged
            }

            _ = try await RepositoryStashes(runner: runner).save(message: stashMessage, includeUntracked: false)
            let stashed = try await service.capture()

            // 储藏列表以储藏后的为准，恢复时不删掉新储藏
            let kept = RepositoryState(
                headBranch: target.headBranch,
                head: target.head,
                references: target.references,
                peeledReferences: target.peeledReferences,
                branchSettings: target.branchSettings,
                stashes: stashed.stashes,
                index: target.index,
                worktree: target.worktree,
                entries: target.entries
            )

            try await service.restore(kept, expecting: stashed, message: message)
        }
    }
}

// MARK: - Stopped Operations

extension RepositoryUndo {
    /// 停在待解决冲突上的合并或反转；没有进行中的操作、是别的操作或没有冲突时为 nil。
    ///
    /// 这两种操作停下后，撤销就是放弃它，仓库回到操作前。
    public func stoppedOperation() async throws -> RepositoryOperationState? {
        async let loadedStatus = runner.status()
        async let loadedFiles = WorkingCopyOperations(runner: runner).stateFiles(OperationProgress.stateFiles)

        let status = try await loadedStatus
        let files = try await loadedFiles

        guard
            let operation = OperationProgress(files: files, head: status.branch.oid)?.state,
            [.merge, .revert].contains(operation),
            status.entries.contains(where: { $0.kind == .conflicted })
        else { return nil }

        return operation
    }

    /// 放弃停下的合并或反转；冲突已解决了一部分时同样放弃。
    ///
    /// - Throws: 已没有进行中的操作或换成了别的操作时抛出 ``RepositoryUndoError/repositoryChanged``，不做任何改动。
    public func abort(_ operation: RepositoryOperationState) async throws {
        try await runner.writeTransaction { runner in
            let operations = WorkingCopyOperations(runner: runner)

            async let loadedStatus = runner.status()
            async let loadedFiles = operations.stateFiles(OperationProgress.stateFiles)

            let head = try await loadedStatus.branch.oid
            let files = try await loadedFiles

            guard OperationProgress(files: files, head: head)?.state == operation else {
                throw RepositoryUndoError.repositoryChanged
            }

            try await operations.finish(operation, action: "abort")
        }
    }
}

// MARK: - Capture

extension RepositoryUndo {
    /// 储藏列表，从新到旧；屏蔽用户的签名与编码配置。
    private func stashList() async throws -> [StashRecord] {
        let output = try await runner.run([
            "-c", "log.showSignature=false", "-c", "i18n.logOutputEncoding=UTF-8",
            "stash", "list", "-z", "--no-color", RepositoryState.stashFormat,
        ])

        return try RepositoryState.parseStashes(output)
    }

    /// 已跟踪文件在工作区里的内容：`stash create` 不改动工作区、索引与储藏列表，只写出储藏提交。
    ///
    /// 工作区与 HEAD 没有差别时它不输出任何内容，这时工作区就是索引。
    private func worktreeTree(index: String) async throws -> String {
        // 只有时间戳变了的已跟踪文件会先被算作改动，刷新索引后又找不到改动时 Git 以 1 退出、不输出任何内容；
        // 这时索引已经刷新，再执行一次就得到确定的结果，真正的失败在第二次照常抛出
        let first = try await runner.execute(["stash", "create"], acceptedExitCodes: [0, 1])
        var output = first.standardOutput

        if first.exitCode == 1 {
            output = try await runner.run(["stash", "create"])
        }

        let commit = String(decoding: output, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)

        guard !commit.isEmpty else {
            return index
        }

        guard GitObjectID.isValid(commit) else {
            throw RepositoryReadError.malformedOutput("stash create")
        }

        return try await objectID(["rev-parse", "--verify", "-q", commit + "^{tree}"])
    }

    /// 仓库配置里各分支段的全部项：按分支名排列，同一分支的项按配置文件中的顺序。
    ///
    /// 恢复时整段重写的分支段会移到配置文件末尾，所以分支段之间的先后不算状态的一部分。
    func branchSettings() async throws -> [BranchSetting] {
        // 只读仓库自己的配置文件；没有分支段时 config 以 1 退出
        let output = try await runner.execute(
            ["config", "-z", "--local", "--get-regexp", "^branch\\..+\\."],
            acceptedExitCodes: [0, 1]
        )

        let sections = Dictionary(grouping: try RepositoryState.parseBranchSettings(output.standardOutput), by: \.branch)
        return sections.keys.sorted().flatMap { sections[$0] ?? [] }
    }

    /// 执行只输出一个对象哈希的命令。
    func objectID(_ arguments: [String]) async throws -> String {
        let output = try await runner.run(arguments)
        let value = String(decoding: output, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)

        guard GitObjectID.isValid(value) else {
            throw RepositoryReadError.malformedOutput(arguments.first ?? "")
        }

        return value
    }
}

// MARK: - References

extension RepositoryUndo {
    /// 分支与标签在一个 `update-ref --stdin` 事务里更新，旧值不符时整体失败；HEAD 随后单独指回。
    private func restoreReferences(
        from current: RepositoryState,
        to target: RepositoryState,
        message: String
    ) async throws {
        var commands = Data()

        for name in Set(current.references.keys).union(target.references.keys).sorted() {
            let command: String? =
                switch (current.references[name], target.references[name]) {
                case (let old?, let new?) where old != new: "update " + name + "\0" + new + "\0" + old + "\0"
                case (nil, let new?): "create " + name + "\0" + new + "\0"
                case (let old?, nil): "delete " + name + "\0" + old + "\0"
                default: nil
                }

            if let command { commands.append(Data(command.utf8)) }
        }

        if !commands.isEmpty {
            _ = try await runner.run(["update-ref", "-m", message, "-z", "--stdin"], input: commands)
        }

        // 指向的分支没变时，HEAD 已随分支一起回到原处
        if let branch = target.headBranch, branch != current.headBranch {
            _ = try await runner.run(["symbolic-ref", "-m", message, "HEAD", branch])
        } else if target.headBranch == nil, let head = target.head, current.headBranch != nil || current.head != head {
            _ = try await runner.run(["update-ref", "--no-deref", "-m", message, "HEAD", head])
        }
    }

    /// 内容有变化的分支段整段换掉：先删掉现有的段，再按目标的顺序逐项写回；只改仓库自己的配置文件。
    ///
    /// 只写键不写值的项写回为 `true`，Git 对布尔项按同样的意思读取。
    ///
    /// - Parameters:
    ///   - current: 现在的分支段，只需包含要比较的分支。
    ///   - target: 要回到的分支段；两边都没有的分支不动。
    func restoreBranchSettings(from current: [BranchSetting], to target: [BranchSetting]) async throws {
        let now = Dictionary(grouping: current, by: \.branch)
        let wanted = Dictionary(grouping: target, by: \.branch)

        for branch in Set(now.keys).union(wanted.keys).sorted() where now[branch] != wanted[branch] {
            if now[branch] != nil {
                _ = try await runner.run(["config", "--local", "--remove-section", "branch." + branch])
            }

            for setting in wanted[branch] ?? [] {
                _ = try await runner.run(["config", "--local", "--add", setting.key, setting.value ?? "true"])
            }
        }
    }

    /// 储藏列表保留两边共同的较旧部分：先删掉现状多出的较新储藏，再从旧到新登记目标里的较新储藏。
    private func restoreStashes(from current: RepositoryState, to target: RepositoryState) async throws {
        let now = current.stashes.map(\.id)
        let wanted = target.stashes.map(\.id)
        var shared = 0

        while
            shared < now.count, shared < wanted.count,
            now[now.count - 1 - shared] == wanted[wanted.count - 1 - shared]
        {
            shared += 1
        }

        for _ in 0 ..< (now.count - shared) {
            _ = try await runner.run(["stash", "drop", "-q", "stash@{0}"])
        }

        for record in target.stashes.prefix(wanted.count - shared).reversed() {
            _ = try await runner.run(["stash", "store", "-q", "-m", record.message, record.id])
        }
    }
}
