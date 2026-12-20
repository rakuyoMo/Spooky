import Foundation
import SpookyCoreBindings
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
        let state = try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoCapture(runner: ffiRunner, cancelToken: token)
        }

        return RepositoryState(ffi: state)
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
        let ffiTarget = target.ffiValue
        let ffiExpected = expected.ffiValue
        let ffiPuttingBack = puttingBack.map(\.ffiValue)
        let ffiTrashing = trashing.map(\.ffiValue)

        try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoRestore(
                runner: ffiRunner,
                target: ffiTarget,
                expected: ffiExpected,
                message: message,
                puttingBack: ffiPuttingBack,
                trashing: ffiTrashing,
                cancelToken: token
            )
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
        let ffiTarget = target.ffiValue
        let ffiCurrent = current.ffiValue
        let ffiTrashed = trashed.map(\.ffiValue)

        return try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoCanRestore(
                runner: ffiRunner,
                target: ffiTarget,
                current: ffiCurrent,
                trashed: ffiTrashed,
                cancelToken: token
            )
        }
    }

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
        let ffiTarget = target.ffiValue
        let ffiExpected = expected.ffiValue

        try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoRestoreStashing(
                runner: ffiRunner,
                target: ffiTarget,
                expected: ffiExpected,
                message: message,
                stashMessage: stashMessage,
                cancelToken: token
            )
        }
    }

    /// 停在待解决冲突上的合并或反转；没有进行中的操作、是别的操作或没有冲突时为 nil。
    ///
    /// 这两种操作停下后，撤销就是放弃它，仓库回到操作前。
    public func stoppedOperation() async throws -> RepositoryOperationState? {
        let operation = try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoStoppedOperation(runner: ffiRunner, cancelToken: token)
        }

        return operation.map(RepositoryOperationState.init(ffi:))
    }

    /// 放弃停下的合并或反转；冲突已解决了一部分时同样放弃。
    ///
    /// - Throws: 已没有进行中的操作或换成了别的操作时抛出 ``RepositoryUndoError/repositoryChanged``，不做任何改动。
    public func abort(_ operation: RepositoryOperationState) async throws {
        let ffiOperation = operation.ffiValue

        try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoAbort(
                runner: ffiRunner,
                operation: ffiOperation,
                cancelToken: token
            )
        }
    }

    /// 仓库配置里各分支段的全部项：按分支名排列，同一分支的项按配置文件中的顺序。
    package func branchSettings() async throws -> [BranchSetting] {
        let settings = try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoBranchSettings(runner: ffiRunner, cancelToken: token)
        }

        return settings.map(BranchSetting.init(ffi:))
    }

    /// 内容有变化的分支段整段换掉：先删掉现有的段，再按目标的顺序逐项写回；只改仓库自己的配置文件。
    package func restoreBranchSettings(
        from current: [BranchSetting],
        to target: [BranchSetting]
    ) async throws {
        let ffiCurrent = current.map(\.ffiValue)
        let ffiTarget = target.map(\.ffiValue)

        try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoRestoreBranchSettings(
                runner: ffiRunner,
                current: ffiCurrent,
                target: ffiTarget,
                cancelToken: token
            )
        }
    }
}
