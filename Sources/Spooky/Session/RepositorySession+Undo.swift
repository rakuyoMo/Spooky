import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - Undo

extension RepositorySession {
    /// 本窗口仓库的撤销栈；没有打开仓库时为 nil。
    var undoHistory: RepositoryUndoHistory? {
        repository.map(engine.undoHistory(for:))
    }

    /// 撤销或重做此刻能否执行；不能执行时给出结构化原因，菜单据此显示。
    ///
    /// 这里只用界面已经读到的结果粗略核对，执行前核心库还会完整核对一次。
    func undoMenuState(redo: Bool) -> UndoMenuState {
        guard let repository, let history = undoHistory else {
            return .empty
        }

        let availabilityContext = HeadlessUndoAvailabilityContext(
            isRemote: repository.host != nil,
            isConnected: connectionState == .connected,
            hasInterruptedWrite: interruptedWrite != nil,
            hasUserWrite: hasUserWrite,
            isRefreshing: isRefreshing,
            inProgressOperation: context?.operation?.headlessAbortedOperation,
            status: status,
            peeledReferences: undoComparedReferences,
            stashIDs: stashes.isLoaded ? stashes.entries.map(\.id) : nil
        )

        return history.menuState(redo: redo, context: availabilityContext)
    }

    /// 撤销最近一次操作：快照记录核对仓库仍是操作后的状态，再恢复成操作前，移进废纸篓的项移回原处；反向操作记录执行反向操作。
    ///
    /// 经写队列执行并记进 Activity；要连接远端的反向操作记在 Remote 页。
    func undoLastOperation() {
        guard
            case .available = undoMenuState(redo: false),
            let history = undoHistory,
            let entry = history.undoEntries.last
        else { return }

        // 撤销重置时工作区有改动，先询问是否储藏
        if askToStashBeforeUndo(entry, in: history) {
            return
        }

        // 只有反向操作会连接远端
        let target: ActivityTarget? =
            switch entry.change {
            case .snapshot: nil
            case .inverse(_, _, _, let inverse): inverse.target
            }

        performGit(
            { runner, output in
                switch entry.change {
                case .snapshot(let before, let after, let trashed):
                    try await RepositoryUndo(runner: runner)
                        .restore(before, expecting: after, message: "undo", puttingBack: trashed)

                case .inverse(_, _, _, let inverse):
                    try await inverse.undo(runner, output)
                }

                // 恢复成功后立即在 action 内推进撤销栈，避免关窗或切仓跳过 success 回调导致栈状态丢失。
                await history.finishUndo(entry)
            },
            operation: .undo(entry.operation),
            target: target,
            undo: .unrecorded
        ) { [weak self] in
            // 反向操作按结构化副作用调整窗口选中
            if let self, case .inverse(_, _, _, let inverse) = entry.change, let effect = inverse.afterUndo {
                apply(effect)
            }
        }
    }

    /// 重做最近撤销的操作：快照记录核对仓库仍是操作前的状态，再恢复成操作后，操作移进废纸篓的项重新移进废纸篓；
    /// 反向操作记录再执行一次准备与原操作，反向操作带着专门的重做时用它代替原操作。
    func redoLastOperation() {
        guard
            case .available = undoMenuState(redo: true),
            let history = undoHistory,
            let entry = history.redoEntries.last
        else { return }

        let operation = OperationDescriptor.redo(entry.operation)

        switch entry.change {
        case .snapshot(let before, let after, let trashed):
            // 重新移进废纸篓的新位置经记录收集，下次撤销据此移回
            let log = TrashLog()

            performGit(
                { runner, _ in
                    try await RepositoryUndo(runner: runner.recording(trash: log))
                        .restore(after, expecting: before, message: "redo", trashing: trashed)

                    // 重做成功后立即在 action 内结算快照重做栈，避免关窗或切仓丢失推进与废纸篓降级检查。
                    await history.finishRedo(
                        entry,
                        change: .snapshot(before: before, after: after, trashed: log.items)
                    )
                },
                operation: operation,
                undo: .unrecorded
            )

        case .inverse(let prepare, let action, let target, let inverse):
            // 反向操作带着专门的重做时用它代替原操作
            let redo = inverse.redo ?? action

            let inverseContext = UndoInverseContext(
                operation: entry.operation,
                action: action,
                target: target,
                prepare: prepare
            )

            // 新的反向操作在原操作之前读出，原操作成功后按推送结果核对再换上；重做与原操作记在 Activity 的同一页
            performGit(
                { runner, output in
                    let prepared = await PreparedInverseResult.prepare(prepare, runner: runner)
                    let log = PushLog()
                    try await prepared.perform(redo, runner: runner, output: output, pushes: log)

                    await history.confirmAndFinishRedoInverse(
                        entry: entry,
                        context: inverseContext,
                        prepared: prepared,
                        trashLog: prepared.trashLog,
                        pushLog: log
                    )
                },
                operation: operation,
                target: target,
                undo: .unrecorded
            ) { [weak self] in
                if let self, let effect = inverse.afterRedo {
                    apply(effect)
                }
            }
        }
    }

    /// 解释并应用撤销或重做完成后的结构化副作用。
    func apply(_ effect: PostUndoEffect) {
        switch effect {
        case .selectRemote(let target, let expected):
            if selectedRemote == expected {
                selectedRemote = target
            }
        }
    }

    /// 按声明包装写操作：可撤销的操作前后各记一次状态，连同移进废纸篓的项成功改动仓库后登记；
    /// 给出反向操作的在操作之前准备，成功后按推送结果核对再登记；不能撤销的操作成功后清空撤销栈。
    ///
    /// - Parameter target: 操作记在 Activity 的 Remote 页的对象，随反向操作记录保存，重做时记在同一页。
    func recordingUndo(
        _ action: @escaping @Sendable (GitRunner, WriteContext) async throws -> Void,
        operation: OperationDescriptor,
        target: ActivityTarget?,
        recording: UndoRecording
    ) -> @Sendable (GitRunner, WriteContext) async throws -> Void {
        guard let history = undoHistory else {
            return action
        }

        switch recording {
        case .unrecorded:
            return action

        case .irreversible:
            return { runner, output in
                try await action(runner, output)
                await history.recordIrreversible(operation)
            }

        case .inverse(let prepare):
            let inverseContext = UndoInverseContext(
                operation: operation,
                action: action,
                target: target,
                prepare: prepare
            )

            // 准备在操作之前读出撤销要用的内容，操作成功后按准备与推送的结果登记
            return { runner, output in
                let prepared = await PreparedInverseResult.prepare(prepare, runner: runner)
                let log = PushLog()
                try await prepared.perform(action, runner: runner, output: output, pushes: log)

                await history.confirmAndRecordInverse(
                    context: inverseContext,
                    prepared: prepared,
                    trashLog: prepared.trashLog,
                    pushLog: log
                )
            }

        case .reversible:
            return recordingSnapshots(action, operation: operation, target: target, asksToStash: false, history: history)

        case .reversibleAskingToStash:
            return recordingSnapshots(action, operation: operation, target: target, asksToStash: true, history: history)
        }
    }
}

// MARK: - Private

extension RepositorySession {
    /// 粗略核对用的分支与标签：引用快照里剥离附注标签后的目标；还没读到快照时不比较。
    private var undoComparedReferences: [String: String]? {
        history.snapshot.map { snapshot in
            Dictionary(
                snapshot.references.filter { $0.isLocal || $0.isTag }.map { ($0.id, $0.objectID) },
                uniquingKeysWith: { first, _ in first }
            )
        }
    }

    /// 撤销重置前工作区有已跟踪文件的改动、且设置开启时，询问是否储藏：储藏时先储藏再回到重置前，不储藏时直接回到重置前；
    /// Abort 不撤销，记录留在栈里。撤销成功后才把记录移到重做栈。
    ///
    /// - Returns: 是否已转为询问。
    private func askToStashBeforeUndo(_ entry: RepositoryUndoEntry, in history: RepositoryUndoHistory) -> Bool {
        let modified = status?.entries.contains { $0.kind == .tracked } ?? false

        guard
            entry.asksToStash,
            modified,
            offersAutoStash,
            let onStashRequest,
            case .snapshot(let before, let after, _) = entry.change
        else { return false }

        let operation = OperationDescriptor.undo(entry.operation)

        // 给出储藏说明时先储藏再恢复，新储藏保留在储藏列表里
        let restore = { @Sendable (runner: GitRunner, stash: String?) in
            let undo = RepositoryUndo(runner: runner)

            if let stash {
                try await undo.restore(before, expecting: after, message: "undo", stashing: stash)
            } else {
                try await undo.restore(before, expecting: after, message: "undo")
            }

            await history.finishUndo(entry)
        }

        let request = AutoStashRequest(
            operation: operation,
            error: nil,
            action: { runner, _ in try await restore(runner, nil) },
            undo: .unrecorded,
            keepsStash: true,
            stashing: { [weak self] message in
                self?.performGit({ runner, _ in try await restore(runner, message) }, operation: operation, undo: .unrecorded)
                    ?? false
            }
        )

        onStashRequest(.autoStash(request))
        return true
    }

    /// 可撤销的操作前后各记一次状态，连同移进废纸篓的项成功改动仓库后登记；操作单独记下的部分各记一步，
    /// 改写了操作描述符时按改写后的登记。合并与反转停在冲突上时记成放弃它的反向操作。
    private func recordingSnapshots(
        _ action: @escaping @Sendable (GitRunner, WriteContext) async throws -> Void,
        operation: OperationDescriptor,
        target: ActivityTarget?,
        asksToStash: Bool,
        history: RepositoryUndoHistory
    ) -> @Sendable (GitRunner, WriteContext) async throws -> Void {
        { runner, output in
            let undo = RepositoryUndo(runner: runner)
            let before = try? await undo.capture()
            let log = TrashLog()
            let steps = UndoSteps()

            let snapshotContext = UndoSnapshotContext(
                defaultOperation: operation,
                action: action,
                target: target,
                asksToStash: asksToStash
            )

            do {
                var context = output
                context.steps = steps
                try await action(runner.recording(trash: log), context)
            } catch {
                // 停在冲突上的反转以失败结束，同样记成放弃它的反向操作，失败照常报告
                await history.finalizeSnapshotFailure(
                    runner: runner,
                    context: snapshotContext,
                    beforeCaptured: before != nil,
                    steps: steps
                )

                throw error
            }

            await history.finalizeSnapshotSuccess(
                runner: runner,
                context: snapshotContext,
                before: before,
                steps: steps,
                trashed: log.items
            )
        }
    }
}
