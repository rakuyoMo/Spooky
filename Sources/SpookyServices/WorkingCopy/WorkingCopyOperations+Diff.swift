import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Diff

extension WorkingCopyOperations {
    /// 按显示选项读取一侧的单文件补丁；重命名条目会校验前后状态一致性。
    public func patch(
        for entry: StatusEntry,
        side: DiffSide,
        options: DiffOptions
    ) async throws -> Data {
        try await withWorkingCopyFFI { token in
            try await workingCopyPatch(
                runner: runner.ffi,
                entry: entry.ffiValue,
                side: side.ffiValue,
                options: options.ffiValue,
                cancelToken: token
            )
        }
    }

    /// 按显示时的选项重新取样并比对指纹，判断文件或暂存区是否仍处于同一状态。
    package func isCurrent(_ snapshot: DiffSnapshot) async throws -> Bool {
        try await withWorkingCopyFFI { token in
            try await workingCopyIsCurrent(
                runner: runner.ffi,
                entry: snapshot.entry.ffiValue,
                options: snapshot.options.ffiValue,
                fingerprint: snapshot.fingerprint,
                cancelToken: token
            )
        }
    }
}

// MARK: - DiffSide + FFI

extension DiffSide {
    /// 转换为 Rust FFI Diff 比较方向枚举。
    package var ffiValue: FfiDiffSide {
        switch self {
        case .staged:
            .staged

        case .unstaged:
            .unstaged
        }
    }
}
