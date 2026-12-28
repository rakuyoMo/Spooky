import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Sequence

extension WorkingCopyOperations {
    /// 用信息框里编辑后的信息提交序列的这一步，再交给 Git 处理后面的步骤；传入期望基准时在写事务内先核对再提交。
    public func continueSequence(
        _ operation: RepositoryOperationState,
        subject: String,
        body: String,
        allowEmpty: Bool = false,
        expectedHead: String? = nil,
        expectedIndexBaseline: String? = nil,
        expectedTheirs: String? = nil
    ) async throws {
        let ffiOperation = operation.ffiValue

        try await withWorkingCopyFFI { token in
            try await workingCopyContinueSequence(
                runner: runner.ffi,
                operation: ffiOperation,
                subject: subject,
                body: body,
                allowEmpty: allowEmpty,
                expectedHead: expectedHead,
                expectedIndexBaseline: expectedIndexBaseline,
                expectedTheirs: expectedTheirs,
                cancelToken: token
            )
        }
    }

    /// 操作是否停在待解决的冲突上：Git 留下了表示停顿的状态文件，且有未合并的文件；须在写事务中调用。
    package func stoppedOnConflicts(marker: String) async throws -> Bool {
        try await withWorkingCopyFFI { token in
            try await workingCopyStoppedOnConflicts(
                runner: runner.ffi,
                marker: marker,
                cancelToken: token
            )
        }
    }
}
