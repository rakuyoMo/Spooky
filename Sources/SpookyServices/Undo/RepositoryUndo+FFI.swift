import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - GitRunner + Undo FFI

extension GitRunner {
    /// 确认远端包装器就绪，经协作取消执行撤销 FFI 调用，并统一转换服务层错误。
    func withUndoFFI<T: Sendable>(
        _ operation: @escaping @Sendable (FfiGitRunner, FfiCancelToken) async throws -> T
    ) async throws -> T {
        try await remote?.requireBundledWrapper()
        let ffiRunner = ffi

        do {
            return try await withRustCancellation { token in
                try await operation(ffiRunner, token)
            }
        } catch {
            throw RustErrorMapping.mapUndoError(error)
        }
    }
}

// MARK: - StashRecord + FFI

extension StashRecord {
    /// 转换为 Rust FFI 储藏记录。
    package var ffiValue: FfiStashRecord {
        FfiStashRecord(
            id: id,
            message: message,
            untracked: untracked
        )
    }

    /// 从 Rust FFI 储藏记录构造领域模型。
    package init(ffi record: FfiStashRecord) {
        self.init(
            id: record.id,
            message: record.message,
            untracked: record.untracked
        )
    }
}

// MARK: - BranchSetting + FFI

extension BranchSetting {
    /// 转换为 Rust FFI 分支配置项记录。
    package var ffiValue: FfiBranchSetting {
        FfiBranchSetting(
            branch: branch,
            key: key,
            value: value
        )
    }

    /// 从 Rust FFI 分支配置项记录构造领域模型。
    package init(ffi setting: FfiBranchSetting) {
        self.init(
            branch: setting.branch,
            key: setting.key,
            value: setting.value
        )
    }
}

// MARK: - RepositoryState + FFI

extension RepositoryState {
    /// 转换为 Rust FFI 仓库状态快照记录。
    package var ffiValue: FfiRepositoryState {
        FfiRepositoryState(
            headBranch: headBranch,
            head: head,
            references: references,
            peeledReferences: peeledReferences,
            branchSettings: branchSettings.map(\.ffiValue),
            stashes: stashes.map(\.ffiValue),
            index: index,
            worktree: worktree,
            entries: entries.map(\.ffiValue)
        )
    }

    /// 从 Rust FFI 仓库状态快照记录构造领域模型。
    package init(ffi state: FfiRepositoryState) {
        self.init(
            headBranch: state.headBranch,
            head: state.head,
            references: state.references,
            peeledReferences: state.peeledReferences,
            branchSettings: state.branchSettings.map(BranchSetting.init(ffi:)),
            stashes: state.stashes.map(StashRecord.init(ffi:)),
            index: state.index,
            worktree: state.worktree,
            entries: state.entries.map(StatusEntry.init(ffi:))
        )
    }
}
