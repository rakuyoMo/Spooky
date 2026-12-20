import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - StashError

/// 储藏操作中 Git 退出码不能表达的失败；储藏始终保留，原始输出随错误带回。
public enum StashError: Error, Sendable {
    /// 没有可储藏的改动；Git 此时以 0 退出，结果中保留它的原文。
    case noLocalChanges(GitCommandResult)

    /// 列表里的序号已不再指向同一个储藏，可能有终端或其它工具同时改动了储藏列表。
    case stashChanged

    /// 储藏已应用但产生冲突，冲突留在工作区，储藏保留。
    case conflicts(GitCommandResult)

    /// 自动储藏之后原操作失败；本地改动保存在说明为 `stash` 的储藏里。
    case operationFailed(stash: String, underlying: any Error)

    /// 自动储藏之后原操作停在待解决的冲突上，储藏没有恢复；本地改动保存在说明为 `stash` 的储藏里。
    case operationConflicts(stash: String)

    /// 原操作已完成，但恢复自动储藏失败；储藏保留。
    case reapplyFailed(stash: String, underlying: any Error)
}

// MARK: - StashFileChange

/// 储藏详情中的一个文件；已跟踪文件的改动在储藏提交里，未跟踪文件在第三个父提交里。
public struct StashFileChange: Sendable, Equatable, Identifiable {
    /// 读取这个文件补丁时使用的提交。
    public let commit: String

    /// 文件的变更记录。
    public let file: CommitFileChange

    /// 文件是否随 “包含未跟踪文件” 一起保存。
    public let isUntracked: Bool

    /// 同一个储藏中路径唯一。
    public var id: String { file.path }

    /// 转换为 Rust FFI 储藏文件变更记录。
    package var ffiValue: FfiStashFileChange {
        FfiStashFileChange(
            commit: commit,
            file: file.ffiValue,
            isUntracked: isUntracked
        )
    }

    /// 从 Rust FFI 储藏文件变更记录构造服务模型。
    package init(ffi: FfiStashFileChange) {
        commit = ffi.commit
        file = CommitFileChange(ffi: ffi.file)
        isUntracked = ffi.isUntracked
    }
}

// MARK: - RepositoryStashes

/// 储藏的读取与写入都在仓库所在的机器上执行；按序号的写入先核对序号与哈希。
public struct RepositoryStashes: Sendable {
    /// 生成要套用的单文件补丁：二进制可还原，不使用外部 diff 与文本转换；储藏与提交的单文件套用共用。
    package static let patchOptions = [
        "--binary", "--no-color", "--no-ext-diff", "--no-textconv", "--full-index",
        "--src-prefix=a/", "--dst-prefix=b/",
    ]

    /// 本机或服务器的命令执行器。
    public let runner: GitRunner

    /// 创建储藏服务，不进行隐式写入。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 读取全部储藏，序号来自 Git 的引用日志选择器，不按位置推算。
    public func list() async throws -> [StashEntry] {
        let entries = try await withStashFFI { ffiRunner, token in
            try await stashList(runner: ffiRunner, cancelToken: token)
        }

        return entries.map(StashEntry.init(ffi:))
    }

    /// 储藏详情的文件列表：已跟踪文件对比基准提交，未跟踪文件全部列为新增。
    public func changes(in stash: StashEntry) async throws -> [StashFileChange] {
        let ffiStash = stash.ffiValue

        let changes = try await withStashFFI { ffiRunner, token in
            try await stashChanges(runner: ffiRunner, stash: ffiStash, cancelToken: token)
        }

        return changes.map(StashFileChange.init(ffi:))
    }

    /// 保存全部或所选文件的改动并清理工作区，返回新储藏的哈希。
    ///
    /// - Parameters:
    ///   - message: 储藏说明；为空时由 Git 生成 `WIP on …`。
    ///   - includeUntracked: 是否一并储藏未跟踪文件；部分储藏只收入所选的未跟踪文件。
    ///   - entries: 部分储藏的文件；nil 表示全部改动。
    @discardableResult
    public func save(
        message: String,
        includeUntracked: Bool,
        entries: [StatusEntry]? = nil
    ) async throws -> String {
        let ffiEntries = entries?.map(\.ffiValue)

        return try await withStashFFI { ffiRunner, token in
            try await stashSave(
                runner: ffiRunner,
                message: message,
                includeUntracked: includeUntracked,
                entries: ffiEntries,
                cancelToken: token
            )
        }
    }

    /// 把改动存成储藏但保留工作区。
    ///
    /// 全部已跟踪改动用 `stash create` 与 `stash store` 生成，不触碰任何文件；
    /// 包含未跟踪文件或只取所选文件时先储藏，再以 `--index` 把同一个储藏原样应用回工作区，因为 `stash create` 不支持这两种情形。
    public func snapshot(
        message: String,
        includeUntracked: Bool,
        entries: [StatusEntry]? = nil
    ) async throws {
        let ffiEntries = entries?.map(\.ffiValue)

        try await withStashFFI { ffiRunner, token in
            try await stashSnapshot(
                runner: ffiRunner,
                message: message,
                includeUntracked: includeUntracked,
                entries: ffiEntries,
                cancelToken: token
            )
        }
    }

    /// 应用一个储藏；`drop` 为真时成功后删除它，即 Pop。冲突时 Git 保留储藏，以 ``StashError/conflicts(_:)`` 报告。
    ///
    /// - Parameters:
    ///   - stash: 列表中的储藏，执行前核对序号仍指向它。
    ///   - restoreIndex: 是否同时恢复暂存区状态。
    ///   - drop: 应用成功后是否删除储藏。
    public func apply(_ stash: StashEntry, restoreIndex: Bool, drop: Bool) async throws {
        let ffiStash = stash.ffiValue

        try await withStashFFI { ffiRunner, token in
            try await stashApply(
                runner: ffiRunner,
                stash: ffiStash,
                restoreIndex: restoreIndex,
                drop: drop,
                cancelToken: token
            )
        }
    }

    /// 删除所选储藏；先核对全部序号，再从大到小删除，删除较新的储藏不会改变较旧储藏的序号。
    public func drop(_ stashes: [StashEntry]) async throws {
        guard !stashes.isEmpty else {
            return
        }

        let ffiStashes = stashes.map(\.ffiValue)

        try await withStashFFI { ffiRunner, token in
            try await stashDrop(
                runner: ffiRunner,
                stashes: ffiStashes,
                cancelToken: token
            )
        }
    }

    /// 只把储藏里一个文件的改动套用到工作区，不改暂存区；套用不上时整体失败，工作区保持不变。
    ///
    /// 补丁按储藏提交的哈希生成，储藏列表随后的变化不影响结果。
    public func apply(_ change: StashFileChange, from stash: StashEntry) async throws {
        let ffiChange = change.ffiValue
        let ffiStash = stash.ffiValue

        try await withStashFFI { ffiRunner, token in
            try await stashApplyFile(
                runner: ffiRunner,
                change: ffiChange,
                stash: ffiStash,
                cancelToken: token
            )
        }
    }

    /// 先储藏全部本地改动（含未跟踪文件），再执行被本地改动挡住的操作，按需在完成后恢复。
    ///
    /// 任何一步失败都停在当前状态：储藏保留，原操作与恢复的失败分别包装成 ``StashError``，原始错误随之带回。
    /// 原操作停在冲突上时不恢复储藏，以 ``StashError/operationConflicts(stash:)`` 说明储藏的去向。
    /// 断线与取消不包装，交给调用方的断线核对与取消处理，也不自动重试。
    ///
    /// - Parameters:
    ///   - message: 储藏说明。
    ///   - reapply: 操作完成后是否恢复储藏（连同暂存区状态）并在成功后删除它。
    ///   - operation: 原操作，在同一仓库写锁中执行。
    public func stashingLocalChanges(
        message: String,
        reapply: Bool,
        operation: @Sendable (GitRunner) async throws -> Void
    ) async throws {
        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)

            let stash = try await service.save(message: message, includeUntracked: true)

            do {
                try await operation(runner)
            } catch {
                throw Self.wrapped(error) {
                    StashError.operationFailed(stash: message, underlying: $0)
                }
            }

            guard reapply else {
                return
            }

            try await service.withStashFFI { ffiRunner, token in
                try await stashReapplyAutoStash(
                    runner: ffiRunner,

                    // swiftformat:disable:next acronyms
                    stashId: stash,
                    message: message,
                    cancelToken: token
                )
            }
        }
    }
}

// MARK: - Private

extension RepositoryStashes {
    /// 断线、取消与储藏自身的错误原样抛出，其余失败包装成说明储藏去向的错误。
    private static func wrapped(
        _ error: any Error,
        as wrap: (any Error) -> StashError
    ) -> any Error {
        if error is RemoteConnectionError || error is CancellationError || error is StashError {
            return error
        }

        if let git = error as? GitError, git.isCancelled {
            return error
        }

        return wrap(error)
    }

    /// 确认远端包装器就绪，经协作取消执行储藏 FFI 调用，并统一转换服务层错误。
    private func withStashFFI<T: Sendable>(
        _ operation: @escaping @Sendable (FfiGitRunner, FfiCancelToken) async throws -> T
    ) async throws -> T {
        try await runner.remote?.requireBundledWrapper()
        let ffiRunner = runner.ffi

        do {
            return try await withRustCancellation { token in
                try await operation(ffiRunner, token)
            }
        } catch {
            throw RustErrorMapping.mapStashError(error)
        }
    }
}
