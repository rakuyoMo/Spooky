import Foundation
import SpookyMacAdapters
import SpookyServices

// MARK: - Write Entry

extension RepositorySession {
    /// 新建、检出、同步和工作区写入共用的写操作入口：仓库空闲时立即执行；正有写操作时排进这个仓库的队列，
    /// 轮到时按当时的状态核对后执行。取消后仍刷新真实状态。
    ///
    /// - Parameters:
    ///   - action: 执行写操作的闭包。
    ///   - operation: 与语言无关的结构化操作描述符，用于 Activity、撤销栈与断线核对报告。
    ///   - progress: 检出、合并、拉取、变基与重置这类占用工作区的操作传入结构化整页进度描述符；其它写操作不传。
    ///   - recordsActivity: 网络与引用操作记入 Activity；工作区的高频写入只用于核对报告，排队期间仍列出等待中的记录，
    ///     开始执行时移除。
    ///   - target: 要连接远端传输对象或引用的操作传入连接的对象，记在 Activity 的 Remote 页，写进记录的图标与标题；
    ///     不传时记在 Repository 页。动作里经 `WriteContext` 另起的记录接在后面。
    ///   - offersAutoStash: 被本地改动挡住时是否按设置询问先储藏，检出、拉取与合并使用。
    ///   - background: 不由用户直接发起的写操作（自动获取）：仓库不空闲时不执行也不排队，用户发起的写操作排进来时停下让路，
    ///     失败只记进 Activity。
    ///   - touchesWorkingCopy: 是否改动工作区或索引；执行期间文件列表据此变灰。
    ///   - undo: 这次写操作能否撤销；没有声明的写操作按不能撤销处理。
    ///   - success: 成功后调用；期间关闭或换了仓库时不调用。
    ///   - failureNote: 失败时补在错误说明前的结构化补充说明，如同步停在了哪一步。
    ///   - available: 排队后轮到时的核对，以本会话调用入口所用的同一条 `can…` 规则；为 nil 时只核对仓库能否写入。
    ///   - withdrawn: 在队列里取消或轮到时没有执行时调用，透传撤回原因以撤回先显示的目标状态。
    ///   - asksToStash: 排进队列的检出：轮到时按那时的状态，有已跟踪文件的修改就按设置先询问是否储藏，询问期间占着轮次。
    ///   - turn: 轮到时询问后接着执行的那一项：在它占着的轮次上执行，不另排队。
    ///   - registered: 写操作被接受（立即开始或入队前）时回调对应 `RepositoryWrite`，供调用方按身份精确取消。
    ///   - started: 开始执行后调用，`writeTask` 已是这个写操作：仓库空闲时在接受时，排队时在轮到时；询问后接着执行的不调用。
    ///   - completion: 写操作实际结束时在主线程回调，传入是否真实成功完成（未出错、未取消且未切换仓库）。
    /// - Returns: 是否已开始执行或已排进队列；仓库不能写入、后台写操作遇上仓库不空闲、询问期间那一项已被取消时为 false。
    @discardableResult
    func performGit(
        _ action: @escaping @Sendable (GitRunner, WriteContext) async throws -> Void,
        operation: OperationDescriptor,
        progress: WorkspaceProgressDescriptor? = nil,
        recordsActivity: Bool = true,
        target: ActivityTarget? = nil,
        offersAutoStash: Bool = false,
        background: Bool = false,
        touchesWorkingCopy: Bool = true,
        undo: UndoRecording = .irreversible,
        success: (() -> Void)? = nil,
        failureNote: (() -> FailureNoteDescriptor?)? = nil,
        available: (@MainActor (RepositorySession) -> Bool)? = nil,
        withdrawn: (@MainActor (WriteQueueReason) -> Void)? = nil,
        asksToStash: Bool = false,
        turn: RepositoryWrite? = nil,
        registered: (@MainActor (RepositoryWrite) -> Void)? = nil,
        started: (@MainActor () -> Void)? = nil,
        completion: (@MainActor (Bool) -> Void)? = nil
    ) -> Bool {
        guard canWrite, let repository else {
            return false
        }

        let writeOperation = GitWriteOperation(
            action: action,
            operation: operation,
            progress: progress,
            recordsActivity: recordsActivity,
            target: target,
            offersAutoStash: offersAutoStash,
            background: background,
            undo: undo,
            success: success,
            failureNote: failureNote,
            completion: completion
        )

        let queue = engine.writeQueue

        // 询问得到答复：仍占着轮次时在这个轮次上执行
        if let turn {
            guard queue.resume(turn) else {
                return false
            }

            registered?(turn)
            execute(writeOperation, as: turn)
            return true
        }

        let write = RepositoryWrite(
            location: repository,
            session: self,
            operation: operation,
            isBackground: background,
            touchesWorkingCopy: touchesWorkingCopy,
            available: available,
            withdraw: withdrawn
        ) { [weak self] write in
            guard let self else {
                return true
            }

            // 排进队列的检出轮到时先看要不要询问储藏，询问期间占着轮次
            if asksToStash, askToStash(before: writeOperation, holding: write) {
                return false
            }

            execute(writeOperation, as: write)
            started?()
            return true
        }

        // 仓库空闲时立即执行
        if queue.begin(write) {
            registered?(write)
            execute(writeOperation, as: write)
            started?()
            return true
        }

        // 后台写操作只在仓库空闲时执行
        guard !background else {
            return false
        }

        // 排队期间列出等待中的记录，它的停止按钮把这一项移出队列
        let record = RepositoryActivity(repository: repository, operation: operation, target: target)
        record.status = .waiting

        record.cancel = { [weak write] in
            if let write { queue.cancel(write) }
        }

        activities.insert(record)
        write.waiting = (record, activities)
        registered?(write)
        queue.enqueue(write)

        return true
    }

    /// 取消指定的写操作：已在本会话执行中时仅取消对应 `writeTask`，仍在排队时立即移出队列并结束等待记录。
    func cancelWrite(_ write: RepositoryWrite) {
        if activeWrite === write {
            writeTask?.cancel()
            return
        }

        engine.writeQueue.cancel(write)
    }

    /// 写操作的 Activity 记录：排过队的接着用等待中的记录；不记 Activity 的写操作开始时移除等待中的记录。
    func activityRecord(for operation: GitWriteOperation, write: RepositoryWrite) -> WriteActivity? {
        let waiting = write.waiting?.record
        write.waiting = nil

        guard operation.recordsActivity else {
            if let waiting {
                activities.remove(waiting)
            }

            return nil
        }

        return WriteActivity(
            activities: activities,
            repository: write.location,
            operation: operation.operation,
            target: operation.target,
            waiting: waiting
        )
    }

    /// 写操作失败时的处理：后台写入只记进 Activity；被本地改动挡住的检出、拉取与合并改为询问是否先储藏，
    /// 用户不储藏时再报告失败。
    func failureReport(
        for operation: GitWriteOperation,
        branch: BranchStatus?,
        in repository: RepositoryLocation,
        send: @escaping (ActivityEvent) -> Void
    ) -> (Error, Bool) -> Void {
        { [weak self] error, cancelled in
            guard let self else { return }

            guard !operation.background else {
                recordQuietFailure(error, cancelled: cancelled, in: repository, send: send)
                return
            }

            let stashing = operation.offersAutoStash && !cancelled
                && offerAutoStash(
                    after: error,
                    operation: operation.operation,
                    action: operation.action,
                    failureNote: operation.failureNote,
                    undo: operation.undo
                )

            if !stashing {
                reportWriteFailure(
                    error,
                    cancelled: cancelled,
                    operation: operation.operation,
                    note: operation.failureNote?(),
                    branch: branch,
                    in: repository
                )
            }
        }
    }
}

// MARK: - GitWriteOperation

/// `performGit` 收下的一次写操作：动作与执行时的选项，立即执行或排到轮到时再执行。
struct GitWriteOperation {
    /// 写操作的动作。
    let action: @Sendable (GitRunner, WriteContext) async throws -> Void

    /// 结构化操作描述符。
    let operation: OperationDescriptor

    /// 整页进度的结构化描述符；不占用工作区的写操作为 nil。
    let progress: WorkspaceProgressDescriptor?

    /// 是否记进 Activity。
    let recordsActivity: Bool

    /// 连接的对象；不连接远端的写操作为 nil。
    let target: ActivityTarget?

    /// 被本地改动挡住时是否询问先储藏。
    let offersAutoStash: Bool

    /// 不由用户直接发起：失败只记进 Activity。
    let background: Bool

    /// 与撤销记录的关系。
    let undo: UndoRecording

    /// 成功后调用。
    let success: (() -> Void)?

    /// 失败时补在错误说明前的结构化补充说明。
    let failureNote: (() -> FailureNoteDescriptor?)?

    /// 写操作实际结束时的完成回调，传入是否真实成功完成。
    let completion: (@MainActor (Bool) -> Void)?
}
