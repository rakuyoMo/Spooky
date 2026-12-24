import Foundation
import SpookyCoreBindings
import SpookyDomain
import SpookyEngine
import SpookyServices

// MARK: - HeadlessUndoSteps + GitRunner

extension HeadlessUndoSteps {
    /// 把到此为止的改动捕获为指定操作描述符的一步。
    package func mark(_ operation: OperationDescriptor, runner: GitRunner) async {
        do {
            try await runner.remote?.requireBundledWrapper()
            let ffiRunner = runner.ffi

            try await withRustCancellation { token in
                await self.mark(operation, runner: ffiRunner, cancelToken: token)
            }
        } catch {
            let trashed = runner.trashLog?.items.count ?? 0
            recordMark(operation, state: nil, trashedCount: trashed)
        }
    }
}

// MARK: - HeadlessRepositoryUndoEngine + GitRunner

extension HeadlessRepositoryUndoEngine {
    /// 一步核对反向操作准备结果与日志并登记到撤销栈，同时回收被丢弃或被拒绝的回调标识。
    @discardableResult
    package func confirmAndRecordInverse(
        operation: OperationDescriptor,
        prepared: HeadlessInversePrepareState,
        trashLog: TrashLog?,
        pushLog: PushLog,
        pushedReference: HeadlessPushedReferenceExpectation?
    ) -> HeadlessInverseRecordOutcome {
        confirmAndRecordInverse(
            operation: operation,
            prepared: prepared,
            trashLog: trashLog?.ffi,
            pushLog: pushLog.ffi,
            pushedReference: pushedReference
        )
    }

    /// 一步核对重做期间的新反向操作准备结果与日志并完成重做登记。
    @discardableResult
    package func confirmAndFinishRedoInverse(
        id: String,
        operation: OperationDescriptor,
        prepared: HeadlessInversePrepareState,
        trashLog: TrashLog?,
        pushLog: PushLog,
        pushedReference: HeadlessPushedReferenceExpectation?
    ) -> HeadlessInverseRedoOutcome {
        confirmAndFinishRedoInverse(
            id: id,
            operation: operation,
            prepared: prepared,
            trashLog: trashLog?.ffi,
            pushLog: pushLog.ffi,
            pushedReference: pushedReference
        )
    }

    /// 结算一次按快照记录撤销的成功写操作。
    package func finalizeSnapshotSuccess(
        runner: GitRunner,
        input: HeadlessSnapshotFinalizeInput
    ) async -> HeadlessSnapshotFinalizeOutcome {
        try? await runner.remote?.requireBundledWrapper()

        return await finalizeSnapshotSuccess(
            runner: runner.ffi,
            input: input
        )
    }

    /// 结算一次失败的快照写操作：若停在合并或反转冲突上，则压入放弃冲突的反向记录。
    package func finalizeSnapshotFailure(
        runner: GitRunner,
        defaultOperation: OperationDescriptor,
        target: ActivityTarget?,
        beforeCaptured: Bool,
        steps: HeadlessUndoSteps,
        conflictCallbackID: UInt64
    ) async -> HeadlessSnapshotFailureOutcome? {
        try? await runner.remote?.requireBundledWrapper()

        return await finalizeSnapshotFailure(
            runner: runner.ffi,
            defaultOperation: defaultOperation,
            target: target,
            beforeCaptured: beforeCaptured,
            steps: steps,
            conflictCallbackID: conflictCallbackID
        )
    }
}

// MARK: - RepositoryOperationState + HeadlessAbortedOperation

extension RepositoryOperationState {
    /// 转换为无头撤销引擎使用的进行中操作枚举。
    package var headlessAbortedOperation: HeadlessAbortedOperation {
        switch self {
        case .merge: .merge
        case .squash: .squash
        case .rebase: .rebase
        case .cherryPick: .cherryPick
        case .revert: .revert
        }
    }
}

extension HeadlessAbortedOperation {
    /// 转换为服务层进行中操作枚举。
    package var repositoryOperationState: RepositoryOperationState {
        switch self {
        case .merge: .merge
        case .squash: .squash
        case .rebase: .rebase
        case .cherryPick: .cherryPick
        case .revert: .revert
        }
    }
}
