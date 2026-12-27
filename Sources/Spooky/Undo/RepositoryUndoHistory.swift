import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - UndoRecording

/// 写操作与撤销记录的关系，由发起写操作的地方声明。
enum UndoRecording {
    /// 记下操作前后的仓库状态；操作改动了仓库、又能安全恢复时可以撤销与重做。
    case reversible

    /// 与 ``reversible`` 相同地记下前后状态；撤销时工作区有已跟踪文件的改动，先询问是否储藏。重置使用。
    case reversibleAskingToStash

    /// 由操作自己给出反向操作，用于快照记不住的内容，如远端设置、assume-unchanged 标记、Git LFS 的启用、
    /// 远端上发布与改名的引用，以及子模块的结构与本地设置。
    ///
    /// 闭包在操作之前执行，读出撤销要用的内容：返回反向操作时，操作成功后记一条；
    /// 返回 nil 表示这次操作不改动要撤销的内容，不碰撤销记录；抛出表示这次操作撤销不了，成功后按 ``irreversible`` 处理。
    case inverse(@Sendable (GitRunner) async throws -> UndoInverse?)

    /// 不能撤销，如删除远端引用或改动提交身份的操作：成功后清空本仓库的撤销记录，菜单说明上一个操作不能撤销。
    case irreversible

    /// 不碰撤销记录：获取、拉取、推送这类与远端之间的传输，自动获取，以及撤销与重做本身；
    /// 更早的记录在恢复前核对仓库状态，不需要这些操作挡住。
    case unrecorded
}

// MARK: - UndoInverse

/// 操作自己给出的反向操作。
struct UndoInverse: Sendable {
    /// 撤销要连接远端时记在 Activity 的 Remote 页的对象；为 nil 时记在 Repository 页。
    var target: ActivityTarget? = nil

    /// 原操作推送新建的远端引用，如发布的分支与标签：原操作结束后按 ``PushLog`` 里这个引用的结果登记，
    /// 新建了它才记一条，已是最新时不碰撤销记录，更新了远端已有的引用时按不能撤销处理。为 nil 时照常登记。
    var pushedReference: (remote: String, reference: String)? = nil

    /// 收集原操作移进废纸篓的项，撤销时据此移回：原操作在它之下执行，有的项废纸篓命令没有报告位置时按不能撤销处理。
    /// 为 nil 时不收集。
    var trashLog: TrashLog? = nil

    /// 撤销放弃的进行中操作，如停在冲突上的合并：仓库停在这个操作上时撤销不算忙碌。为 nil 时进行中的操作挡住撤销。
    var abortedOperation: RepositoryOperationState? = nil

    /// 撤销时执行，输出经第二个参数送进 Activity：先核对前提，仓库已不是操作后的样子时抛出
    /// ``RepositoryUndoError/repositoryChanged``，不做任何改动。
    let undo: @Sendable (GitRunner, WriteContext) async throws -> Void

    /// 重做时代替原操作执行，如复用撤销时留下的子模块 Git 目录重新添加；为 nil 时再执行一次原操作。
    var redo: (@Sendable (GitRunner, WriteContext) async throws -> Void)? = nil

    /// 撤销成功后需执行的结构化窗口状态调整；为 nil 时不调整。
    var afterUndo: PostUndoEffect? = nil

    /// 重做成功后需执行的结构化窗口状态调整；为 nil 时不调整。
    var afterRedo: PostUndoEffect? = nil
}

// MARK: - PreparedInverseResult

/// 在原操作之前执行反向操作准备闭包的结果。
enum PreparedInverseResult: Sendable {
    /// 读出了反向操作。
    case prepared(UndoInverse)

    /// 这次操作不改动要撤销的内容。
    case unchanged

    /// 准备失败，这次操作撤销不了。
    case unavailable

    /// 需要收集废纸篓位置的日志。
    var trashLog: TrashLog? {
        if case .prepared(let inverse) = self {
            return inverse.trashLog
        }

        return nil
    }

    /// 执行准备闭包；失败不抛出，原操作照常执行。
    static func prepare(
        _ prepare: @Sendable (GitRunner) async throws -> UndoInverse?,
        runner: GitRunner
    ) async -> Self {
        do {
            return try await prepare(runner).map(Self.prepared) ?? .unchanged
        } catch {
            return .unavailable
        }
    }

    /// 执行原操作：推送的逐条结果记进 `log`；反向操作带着废纸篓记录时，原操作移进废纸篓的项记进它。
    func perform(
        _ action: @Sendable (GitRunner, WriteContext) async throws -> Void,
        runner: GitRunner,
        output: WriteContext,
        pushes log: PushLog
    ) async throws {
        try await action(runner.recording(trash: trashLog, pushes: log), output)
    }
}

// MARK: - RepositoryUndoEntry

/// 一次可撤销的写操作：结构化操作描述符与撤销、重做的办法。
struct RepositoryUndoEntry: Identifiable, Sendable {
    /// 撤销与重做的办法。
    enum Change: Sendable {
        /// 操作前后的仓库状态与操作移进废纸篓的项：撤销回到操作前，重做回到操作后；废纸篓里的项撤销时移回原处，重做时重新移进废纸篓。
        case snapshot(before: RepositoryState, after: RepositoryState, trashed: [TrashedItem])

        /// 操作自己给出的反向操作：撤销时执行它；重做时再执行一次准备与原操作（反向操作带着专门的重做时用它代替原操作），
        /// 换上新读出的反向操作。
        ///
        /// `target` 是原操作记在 Activity 的 Remote 页的对象，重做时同样记在那里；为 nil 时记在 Repository 页。
        case inverse(
            prepare: @Sendable (GitRunner) async throws -> UndoInverse?,
            action: @Sendable (GitRunner, WriteContext) async throws -> Void,
            target: ActivityTarget?,
            inverse: UndoInverse
        )
    }

    /// 在撤销栈与重做栈之间移动时用来找回同一项。
    let id: UUID

    /// 结构化操作描述符，菜单由表现层渲染为 “Undo <名称>”。
    let operation: OperationDescriptor

    /// 撤销与重做的办法。
    let change: Change

    /// 撤销时工作区有已跟踪文件的改动，先询问是否储藏。
    var asksToStash: Bool

    /// 创建一条可撤销记录。
    init(
        id: UUID = UUID(),
        operation: OperationDescriptor,
        change: Change,
        asksToStash: Bool = false
    ) {
        self.id = id
        self.operation = operation
        self.change = change
        self.asksToStash = asksToStash
    }
}

// MARK: - UndoInverseContext

/// 反向操作登记与重做复用的执行上下文。
struct UndoInverseContext: Sendable {
    /// 操作描述符。
    let operation: OperationDescriptor

    /// 原写操作动作。
    let action: @Sendable (GitRunner, WriteContext) async throws -> Void

    /// 原操作记在 Activity 的 Remote 页的对象。
    let target: ActivityTarget?

    /// 操作前的反向准备闭包。
    let prepare: @Sendable (GitRunner) async throws -> UndoInverse?
}

// MARK: - UndoSnapshotContext

/// 按快照记录撤销的写操作结算上下文。
struct UndoSnapshotContext: Sendable {
    /// 写操作的默认描述符。
    let defaultOperation: OperationDescriptor

    /// 写操作动作，停在冲突上时用于重做。
    let action: @Sendable (GitRunner, WriteContext) async throws -> Void

    /// 记在 Activity 的 Remote 页的对象。
    let target: ActivityTarget?

    /// 撤销最后一步时是否询问储藏。
    let asksToStash: Bool
}

// MARK: - RepositoryUndoHistory

/// 一个仓库撤销与重做栈的 `@Observable` UI 桥接层：栈状态机、菜单计算与快照结算委托给无头 `HeadlessRepositoryUndoEngine`。
@MainActor
@Observable
final class RepositoryUndoHistory {
    /// Swift 侧承载反向操作闭包的载荷记录。
    private struct InverseBundle: Sendable {
        /// 重做前重新读取反向操作的准备闭包。
        let prepare: @Sendable (GitRunner) async throws -> UndoInverse?

        /// 原写操作或冲突重做动作。
        let action: @Sendable (GitRunner, WriteContext) async throws -> Void

        /// 原操作记在 Activity 的 Remote 页的对象。
        let target: ActivityTarget?

        /// 当前生效的反向操作。
        let inverse: UndoInverse
    }

    /// 底层无头撤销栈引擎。
    @ObservationIgnored
    let core: HeadlessRepositoryUndoEngine

    /// 可以撤销的操作，最近的在最后。
    private(set) var undoEntries: [RepositoryUndoEntry] = []

    /// 撤销过、可以重做的操作，最近撤销的在最后。
    private(set) var redoEntries: [RepositoryUndoEntry] = []

    /// 上一个写操作不能撤销时它的结构化操作描述符；记下新的可撤销操作后清除。
    private(set) var irreversibleOperation: OperationDescriptor? = nil

    /// 下一个分配给反向操作闭包的回调标识。
    @ObservationIgnored
    private var nextCallbackID: UInt64 = 1

    /// 按 `callbackID` 索引的反向操作闭包表。
    @ObservationIgnored
    private var inverseBundles: [UInt64: InverseBundle] = [:]

    /// 正在等待绑定冲突撤销闭包的回调标识集合，用于在闭包登记完成前抑制中间态同步通知。
    @ObservationIgnored
    private var pendingConflictCallbackIDs: Set<UInt64> = []

    /// 创建撤销历史桥接实例，默认使用独立的无头仓库撤销栈引擎。
    ///
    /// - Parameter core: 无头仓库撤销栈引擎实例。
    init(core: HeadlessRepositoryUndoEngine = HeadlessRepositoryUndoEngine()) {
        self.core = core

        core.onDroppedCallbackIDs = { [weak self] dropped in
            self?.cleanupDropped(dropped)
        }

        core.onChange = { [weak self] _ in
            guard let self, !hasUnboundPendingConflictEntry() else {
                return
            }

            syncFromCore()
        }

        syncFromCore()
    }

    /// 查询当前 Undo 或 Redo 菜单项的结构化状态。
    func menuState(redo: Bool, context: HeadlessUndoAvailabilityContext) -> UndoMenuState {
        core.menuState(redo: redo, context: context)
    }

    /// 记下一次可撤销的操作；新的操作让之前撤销过的操作不能再重做。
    func record(_ entry: RepositoryUndoEntry) {
        let kind = makeHeadlessKind(from: entry.change)
        let dropped = core.record(HeadlessUndoEntry(
            id: entry.id.uuidString,
            operation: entry.operation,
            kind: kind,
            asksToStash: entry.asksToStash
        ))

        cleanupDropped(dropped)
    }

    /// 记下一次不能撤销的操作：之前的记录不再能按顺序回退，全部清空。
    func recordIrreversible(_ operation: OperationDescriptor) {
        let dropped = core.recordIrreversible(operation)
        cleanupDropped(dropped)
    }

    /// 撤销完成：这一项移到重做栈。
    func finishUndo(_ entry: RepositoryUndoEntry) {
        _ = core.finishUndo(id: entry.id.uuidString)
    }

    /// 重做完成：这一项带着重做后的撤销办法回到撤销栈，如重新移进废纸篓后的位置、新读出的反向操作。
    ///
    /// 若 `.snapshot` 重做后有条目未能取回废纸篓位置（`location == nil`），则降级为不可撤销。
    ///
    /// - Parameter change: 重做后的撤销办法；为 nil 时这次重做没有改动要撤销的内容，这一项不再回到撤销栈。
    func finishRedo(_ entry: RepositoryUndoEntry, change: RepositoryUndoEntry.Change?) {
        if case .snapshot(_, _, let trashed) = change, !trashed.allSatisfy({ $0.location != nil }) {
            recordIrreversible(entry.operation)
            return
        }

        let newKind = change.map(makeHeadlessKind(from:))
        let dropped = core.finishRedo(id: entry.id.uuidString, newKind: newKind)
        cleanupDropped(dropped)
    }
}

// MARK: - Finalization

extension RepositoryUndoHistory {
    /// 核对反向操作准备结果与日志并登记到撤销栈。
    func confirmAndRecordInverse(
        context: UndoInverseContext,
        prepared: PreparedInverseResult,
        trashLog: TrashLog?,
        pushLog: PushLog
    ) {
        let (state, pushedReference) = registerPrepared(prepared, context: context)

        let outcome = core.confirmAndRecordInverse(
            operation: context.operation,
            prepared: state,
            trashLog: trashLog,
            pushLog: pushLog,
            pushedReference: pushedReference
        )

        switch outcome {
        case .record(_, let dropped), .unchanged(let dropped), .irreversible(let dropped):
            cleanupDropped(dropped)
        }
    }

    /// 核对重做期间的新反向操作准备结果与日志并完成重做登记。
    func confirmAndFinishRedoInverse(
        entry: RepositoryUndoEntry,
        context: UndoInverseContext,
        prepared: PreparedInverseResult,
        trashLog: TrashLog?,
        pushLog: PushLog
    ) {
        let (state, pushedReference) = registerPrepared(prepared, context: context)

        let outcome = core.confirmAndFinishRedoInverse(
            id: entry.id.uuidString,
            operation: entry.operation,
            prepared: state,
            trashLog: trashLog,
            pushLog: pushLog,
            pushedReference: pushedReference
        )

        switch outcome {
        case .record(_, let dropped), .unchanged(let dropped), .irreversible(let dropped):
            cleanupDropped(dropped)
        }
    }

    /// 结算一次按快照记录撤销的成功写操作：停在冲突上时先登记放弃冲突的反向操作闭包再对外同步撤销栈。
    func finalizeSnapshotSuccess(
        runner: GitRunner,
        context: UndoSnapshotContext,
        before: RepositoryState?,
        steps: UndoSteps,
        trashed: [TrashedItem]
    ) async {
        let conflictCallbackID = allocateCallbackID()
        pendingConflictCallbackIDs.insert(conflictCallbackID)

        let input = HeadlessSnapshotFinalizeInput(
            defaultOperation: context.defaultOperation,
            target: context.target,
            asksToStash: context.asksToStash,
            before: before,
            steps: steps.core,
            trashed: trashed,
            conflictCallbackID: conflictCallbackID
        )

        let outcome = await core.finalizeSnapshotSuccess(runner: runner, input: input)
        pendingConflictCallbackIDs.remove(conflictCallbackID)

        switch outcome {
        case .stoppedOnConflict(_, let aborted, let dropped):
            cleanupDropped(dropped)

            let inverse = Self.conflictAbortInverse(
                aborted.repositoryOperationState,
                action: context.action
            )
            inverseBundles[conflictCallbackID] = InverseBundle(
                prepare: { _ in inverse },
                action: context.action,
                target: context.target,
                inverse: inverse
            )
            syncFromCore()

        case .recordedSnapshots(_, let dropped), .irreversible(_, let dropped):
            inverseBundles.removeValue(forKey: conflictCallbackID)
            cleanupDropped(dropped)
            syncFromCore()
        }
    }

    /// 结算一次失败的快照写操作：若停在合并或反转冲突上，则先登记放弃冲突的反向操作闭包再对外同步撤销栈。
    func finalizeSnapshotFailure(
        runner: GitRunner,
        context: UndoSnapshotContext,
        beforeCaptured: Bool,
        steps: UndoSteps
    ) async {
        let conflictCallbackID = allocateCallbackID()
        pendingConflictCallbackIDs.insert(conflictCallbackID)

        let outcome = await core.finalizeSnapshotFailure(
            runner: runner,
            defaultOperation: context.defaultOperation,
            target: context.target,
            beforeCaptured: beforeCaptured,
            steps: steps.core,
            conflictCallbackID: conflictCallbackID
        )

        pendingConflictCallbackIDs.remove(conflictCallbackID)

        guard let outcome else {
            inverseBundles.removeValue(forKey: conflictCallbackID)
            return
        }

        cleanupDropped(outcome.droppedCallbackIDs)

        let inverse = Self.conflictAbortInverse(
            outcome.abortedOperation.repositoryOperationState,
            action: context.action
        )
        inverseBundles[conflictCallbackID] = InverseBundle(
            prepare: { _ in inverse },
            action: context.action,
            target: context.target,
            inverse: inverse
        )
        syncFromCore()
    }
}

// MARK: - Private

extension RepositoryUndoHistory {
    /// 合并或反转停在冲突上时的反向操作：撤销放弃冲突，重做再次执行原操作且停在同一冲突上不算失败。
    private static func conflictAbortInverse(
        _ operation: RepositoryOperationState,
        action: @escaping @Sendable (GitRunner, WriteContext) async throws -> Void
    ) -> UndoInverse {
        UndoInverse(
            abortedOperation: operation,
            undo: { runner, _ in try await RepositoryUndo(runner: runner).abort(operation) },
            redo: { runner, output in
                do {
                    try await action(runner, output)
                } catch {
                    guard (try? await RepositoryUndo(runner: runner).stoppedOperation()) == operation else {
                        throw error
                    }
                }
            }
        )
    }

    /// 分配单调递增的反向操作闭包标识。
    private func allocateCallbackID() -> UInt64 {
        let id = nextCallbackID
        nextCallbackID = nextCallbackID.addingReportingOverflow(1).partialValue
        return id
    }

    /// 将准备结果预登记进闭包表并构造传给无头引擎的准备状态与推送期望。
    private func registerPrepared(
        _ prepared: PreparedInverseResult,
        context: UndoInverseContext
    ) -> (HeadlessInversePrepareState, HeadlessPushedReferenceExpectation?) {
        switch prepared {
        case .prepared(let inverse):
            let callbackID = allocateCallbackID()
            inverseBundles[callbackID] = InverseBundle(
                prepare: context.prepare,
                action: context.action,
                target: context.target,
                inverse: inverse
            )

            let meta = HeadlessInverseEntryMetadata(
                callbackID: callbackID,
                target: inverse.target,
                abortedOperation: inverse.abortedOperation?.headlessAbortedOperation,
                afterUndo: inverse.afterUndo,
                afterRedo: inverse.afterRedo,
                asksToStash: false
            )

            let pushed = inverse.pushedReference.map {
                HeadlessPushedReferenceExpectation(remote: $0.remote, reference: $0.reference)
            }

            return (.prepared(meta), pushed)

        case .unchanged:
            return (.unchanged, nil)

        case .unavailable:
            return (.unavailable, nil)
        }
    }

    /// 把 Swift 侧条目变更载荷转换为无头引擎条目载荷，并登记反向操作闭包。
    private func makeHeadlessKind(from change: RepositoryUndoEntry.Change) -> HeadlessUndoEntryKind {
        switch change {
        case .snapshot(let before, let after, let trashed):
            return .snapshot(before: before, after: after, trashed: trashed)

        case .inverse(let prepare, let action, let target, let inverse):
            let callbackID = allocateCallbackID()
            inverseBundles[callbackID] = InverseBundle(
                prepare: prepare,
                action: action,
                target: target,
                inverse: inverse
            )

            return .inverse(
                callbackID: callbackID,
                target: inverse.target,
                abortedOperation: inverse.abortedOperation?.headlessAbortedOperation,
                afterUndo: inverse.afterUndo,
                afterRedo: inverse.afterRedo,
                trashed: inverse.trashLog?.items ?? []
            )
        }
    }

    /// 从无头引擎的条目快照还原 Swift 侧表现层条目。
    private func makeEntry(from headless: HeadlessUndoEntry) -> RepositoryUndoEntry? {
        let change: RepositoryUndoEntry.Change

        switch headless.kind {
        case .snapshot(let before, let after, let trashed):
            change = .snapshot(before: before, after: after, trashed: trashed)

        case .inverse(let callbackID, _, _, _, _, _):
            guard let bundle = inverseBundles[callbackID] else {
                return nil
            }

            change = .inverse(
                prepare: bundle.prepare,
                action: bundle.action,
                target: bundle.target,
                inverse: bundle.inverse
            )
        }

        return RepositoryUndoEntry(
            id: UUID(uuidString: headless.id) ?? UUID(),
            operation: headless.operation,
            change: change,
            asksToStash: headless.asksToStash
        )
    }

    /// 回收已被淘汰或被拒绝的反向操作闭包。
    private func cleanupDropped(_ dropped: [UInt64]) {
        for id in dropped {
            inverseBundles.removeValue(forKey: id)
        }
    }

    /// 检查无头撤销栈是否包含尚未完成闭包登记的冲突条目，用于抑制中间态同步丢失。
    private func hasUnboundPendingConflictEntry() -> Bool {
        guard !pendingConflictCallbackIDs.isEmpty else {
            return false
        }

        return core.undoEntries.contains { entry in
            if case .inverse(let callbackID, _, _, _, _, _) = entry.kind {
                return pendingConflictCallbackIDs.contains(callbackID) && inverseBundles[callbackID] == nil
            }

            return false
        }
    }

    /// 将无头引擎的栈内容同步到 `@Observable` 属性。
    private func syncFromCore() {
        undoEntries = core.undoEntries.compactMap(makeEntry(from:))
        redoEntries = core.redoEntries.compactMap(makeEntry(from:))
        irreversibleOperation = core.irreversibleOperation
    }
}
