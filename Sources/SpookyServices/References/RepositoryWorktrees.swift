import SpookyCoreBindings
import SpookyDomain

// MARK: - WorktreeRepairProblem

/// 工作树修复时首个未满足的条件。
public enum WorktreeRepairProblem: Error, Sendable, Equatable {
    /// 工作树已经有效或已不在登记中。
    case notNeeded

    /// 选中的目录不存在。
    case directoryMissing

    /// 选中的目录没有 `.git` 文件。
    case gitFileMissing

    /// `.git` 无法读取或不含有效的 gitdir 声明。
    case gitFileUnreadable

    /// `.git` 指向另一仓库的工作树登记。
    case otherRepository
}

// MARK: - RepositoryWorktrees

/// 仓库工作树的清单、变更与修复，所有路径均属于仓库所在的机器。
public struct RepositoryWorktrees: Sendable {
    /// 仓库的共享执行器。
    public let runner: GitRunner

    /// 创建服务，留待调用时执行 Git 操作。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 列出全部工作树并标记当前工作树。
    public func list() async throws -> [Worktree] {
        let values = try await runner.withReferenceFFI { token in
            try await worktreesList(runner: runner.ffi, cancelToken: token)
        }

        return values.map(Worktree.init(ffiValue:))
    }

    /// 新建工作树并检出指定版本。
    public func add(
        at path: String,
        revision: String,
        detach: Bool,
        force: Bool,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        // Rust 仍按命令执行次序流出进度，由调用方同步转发到活动记录。
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withReferenceFFI { token in
            try await worktreesAdd(
                runner: runner.ffi,
                path: path,
                revision: revision,
                detach: detach,
                force: force,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 把工作树移到新位置，保留工作区改动。
    public func move(_ worktree: Worktree, to destination: String) async throws {
        try await runner.withReferenceFFI { token in
            try await worktreesMove(
                runner: runner.ffi,
                path: worktree.path,
                destination: destination,
                cancelToken: token
            )
        }
    }

    /// 删除工作树；目录已不存在时只清除登记。
    public func remove(_ worktree: Worktree, force: Bool) async throws {
        try await runner.withReferenceFFI { token in
            try await worktreesRemove(
                runner: runner.ffi,
                path: worktree.path,
                force: force,
                cancelToken: token
            )
        }
    }

    /// 修复手动移走的工作树与仓库之间的连接。
    public func repair(at location: String) async throws {
        try await runner.withReferenceFFI { token in
            try await worktreesRepair(runner: runner.ffi, location: location, cancelToken: token)
        }
    }

    /// 核对选定目录的 Git 登记能否用于修复工作树。
    public func validateRepair(of worktree: Worktree, at directory: String) async throws {
        try await runner.withReferenceFFI { token in
            try await worktreesValidateRepair(
                runner: runner.ffi,
                path: worktree.path,
                directory: directory,
                cancelToken: token
            )
        }
    }

}

// MARK: - Worktree + FFI

extension Worktree {
    /// 将 Rust 返回的登记映射为领域模型。
    fileprivate init(ffiValue value: FfiWorktree) {
        self.init(
            path: value.path,
            head: value.head,
            branch: value.branch,
            isMain: value.isMain,
            isCurrent: value.isCurrent,
            isBare: value.isBare,
            lockReason: value.lockReason,
            prunableReason: value.prunableReason
        )
    }
}
