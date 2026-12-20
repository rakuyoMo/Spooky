import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Conflict Operations

extension WorkingCopyOperations {
    /// 冲突向导的三方原文与工作区文件。
    public func conflictContents(of entry: StatusEntry) async throws -> ConflictContents {
        let ffiContents = try await withWorkingCopyFFI { token in
            try await workingCopyConflictContents(
                runner: runner.ffi,
                entry: entry.ffiValue,
                cancelToken: token
            )
        }

        return ConflictContents(ffi: ffiContents)
    }

    /// 把冲突文件的工作区恢复到指定版本，索引里的冲突保持不变。
    public func restoreConflicts(_ entries: [StatusEntry], to version: ConflictVersion) async throws {
        let ffiEntries = entries.map(\.ffiValue)
        let ffiVersion = version.ffiValue

        try await withWorkingCopyFFI { token in
            try await workingCopyRestoreConflicts(
                runner: runner.ffi,
                entries: ffiEntries,
                version: ffiVersion,
                cancelToken: token
            )
        }
    }
}

// MARK: - FFI Conversions

extension ConflictVersion {
    /// 转换为 Rust FFI 冲突版本枚举。
    package var ffiValue: FfiConflictVersion {
        switch self {
        case .unmerged:
            .unmerged

        case .ours:
            .ours

        case .theirs:
            .theirs

        case .base:
            .base
        }
    }
}

extension ConflictContents {
    /// 从 Rust FFI 冲突内容记录构造领域模型。
    package init(ffi contents: FfiConflictContents) {
        self.init(
            base: contents.base,
            ours: contents.ours,
            theirs: contents.theirs,
            worktree: contents.worktree,
            worktreeModified: contents.worktreeModifiedEpochSecs.map {
                Date(timeIntervalSince1970: $0)
            }
        )
    }
}
