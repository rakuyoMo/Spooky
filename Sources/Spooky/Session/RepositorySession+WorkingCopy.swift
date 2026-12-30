import Foundation
import SpookyMacAdapters

// MARK: - Working Copy

extension RepositorySession {
    /// 本会话的暂存正在执行：只有受影响的行禁用，其它行的勾选框仍可点，文件列表不因它变灰。
    var isStaging: Bool {
        staging == .running
    }

    /// 受影响的行先显示目标状态，再执行命令；仓库正有写操作时整个请求排进队列，轮到时才执行。
    /// 本会话的暂存排着或正在执行时，新的请求并进它，在同一个写操作里接着执行。
    /// 任何失败都会撤回临时状态，排在后面的请求一并丢弃；在队列里取消或轮到时没有执行同样撤回。
    func stage(_ entries: [StatusEntry], staged: Bool) {
        guard canToggleStaging else { return }

        let eligible = entries.filter {
            stagingOverrides[StatusRowID(path: $0.path, kind: $0.kind)] == nil
        }

        guard !eligible.isEmpty else { return }

        let request = generation

        // 暂存排着或正在执行时由无头状态机合并入队；不可写时拒绝并返回
        guard engineHandle.staging.submit(eligible, staged: staged, canWrite: canWrite) else {
            return
        }

        let submitted = performGit(
            { [weak self] runner, _ in
                var next: WorkingCopyStagingEngine.Request? = WorkingCopyStagingEngine.Request(
                    entries: eligible,
                    staged: staged
                )

                // 一次执行一个请求，做完再取排在后面的；失败时后面的请求不再执行
                do {
                    while let current = next {
                        try await WorkingCopyOperations(runner: runner)
                            .stage(current.entries, staged: current.staged)

                        next = await self?.nextStaging(request)
                    }
                } catch {
                    await self?.endStaging(request)
                    throw error
                }
            },
            operation: staged ? .workingCopy(.stage) : .workingCopy(.unstage),
            recordsActivity: false,
            undo: .reversible,
            withdrawn: { [weak self] _ in self?.withdrawStaging(request) },
            started: { [weak self] in
                guard let self, generation == request else { return }
                engineHandle.staging.markStarted()
            }
        )

        if !submitted {
            engineHandle.staging.withdraw()
        }
    }

    /// 撤回勾选框的临时状态；本会话的暂存还排在队列里时保留，它轮到时照样执行。
    func dropStagingOverrides() {
        engineHandle.staging.dropOverridesIfNotWaiting()
    }

    /// 全部动作同时供主菜单、工具栏与提交区调用。
    func stageAll(staged: Bool) {
        stage(status?.entries.filter { staged ? $0.hasUnstagedChanges : $0.hasStagedChanges } ?? [], staged: staged)
    }

    /// 丢弃先确认，确认对话框关闭后才开始 Git 操作：已跟踪的改动恢复到最后一次提交，未跟踪文件移进废纸篓。
    ///
    /// 服务器仓库的确认写明在服务器上覆盖，没有可用的废纸篓时写明永久删除未跟踪文件，并可以勾选不再提醒。
    ///
    /// - Parameters:
    ///   - entries: 要丢弃的文件。
    ///   - all: 是否丢弃全部改动，确认的标题与主按钮随之不同。
    func discard(_ entries: [StatusEntry], all: Bool = false) {
        guard canWrite, !entries.isEmpty, let repository else { return }

        let request = generation
        let removal = fileRemoval
        let prompt = ConfirmationPrompt.discardChanges(
            all: all,
            paths: entries.map(\.path),
            location: repository,
            removal: removal
        )

        let perform = { [weak self] in
            guard let self, generation == request else { return }

            performGit(
                { runner, _ in
                    try await WorkingCopyOperations(runner: runner).discard(entries, removal: removal)
                },
                operation: .workingCopy(.discard),
                recordsActivity: false,
                undo: .reversible,
                available: { $0.canDiscard(entries) }
            )
        }

        guard repository.host != nil else {
            onConfirm?(ConfirmationRequest(
                prompt: prompt,
                helpArticle: .discard,
                action: perform
            ))
            return
        }

        confirmOnServer(
            .discardChanges,
            prompt: prompt,
            helpArticle: .discard,
            action: perform
        )
    }

    /// 暂存与丢弃使用正在显示的快照，确认期间的变化由核心库拒绝。
    func apply(file: Int, hunk: Int, lines: Set<Int>, discard: Bool) {
        guard canWrite, let snapshot = diffSnapshot else { return }
        let request = generation
        let selectedBlock = lines.isEmpty ? nil : diffSelections.target(file: file, hunk: hunk)

        // 中断报告沿用块头按钮的结构化动作种类。
        let operationKind: WorkingCopyOperationKind =
            switch (discard, snapshot.side, lines.count) {
            case (true, _, 0): .discardChunk
            case (true, _, 1): .discardLine
            case (true, _, _): .discardLines
            case (false, .staged, 0): .unstageChunk
            case (false, .staged, 1): .unstageLine
            case (false, .staged, _): .unstageLines
            case (false, .unstaged, 0): .stageChunk
            case (false, .unstaged, 1): .stageLine
            case (false, .unstaged, _): .stageLines
            }

        let perform: () -> Void = { [weak self] in
            guard let self, generation == request else { return }
            let accepted = performGit(
                { runner, _ in
                    try await WorkingCopyOperations(runner: runner)
                        .apply(
                            snapshot,
                            file: file,
                            hunk: hunk,
                            lines: lines,
                            discard: discard
                        )
                },
                operation: .workingCopy(operationKind),
                recordsActivity: false,
                undo: .reversible
            )
            if accepted { diffSelections.clear(selectedBlock) }
        }

        // 丢弃块或行默认先确认；General 设置里关掉警告或在确认对话框里勾选不再提醒后直接丢弃。
        guard discard, isConfirmationEnabled(.discardChunks), let repository else {
            perform()
            return
        }

        // 本机与服务器仓库的确认都可以勾选不再提醒，与 General 设置里的警告是同一项
        onConfirm?(ConfirmationRequest(
            prompt: .discardSelection(location: repository),
            suppression: .discardChunks,
            onSuppress: { [weak self] in
                self?.disableConfirmation(.discardChunks)
            },
            action: perform
        ))
    }

    /// 修补载入最近信息，退出修补时恢复普通提交草稿。
    ///
    /// 提交进行中不进入修补，提交后等待重置期间不切换修补：保存的普通草稿只留给成功后的重置。
    /// 进入修补按 ``canAmend``：edit 停顿时载入的是当前 HEAD 的信息。
    func setAmend(_ enabled: Bool) {
        guard enabled != amend, commitResetTask == nil else { return }

        if engineHandle.setAmend(enabled) {
            syncCommitDraftFromEngine()
        }
    }

    /// 提交失败保留草稿；注释行先按引擎运行配置询问或删除。
    func commit() {
        guard canCommit else { return }

        let amend = amend
        let signOff = EngineSettings.load(from: engine.persistence).addsCommitSignOff
        let skipHooks = skipHooks
        let baseline = captureCommitBaseline(amend: amend)

        guard isCommitBaselineCurrent(baseline, amend: amend) else {
            reportStaleCommitBaseline(operation: amend ? .workingCopy(.amend) : .workingCopy(.commit))
            return
        }

        // 询问注释行前冻结选项与工作区基准，⌥ 快速修补松开或弹窗期间外部刷新都不会改写提交目标。
        prepareCommitMessage { [weak self] message in
            guard let self, generation == baseline.requestGeneration else { return }

            confirmCommit(
                CommitMessage.parts(of: message),
                amend: amend,
                signOff: signOff,
                skipHooks: skipHooks,
                frozenBaseline: baseline
            )
        }
    }

    /// 提交整理好的信息；进行中的操作没有任何改动时，按警告设置先确认建空提交还是中止。
    ///
    /// - Parameters:
    ///   - message: 已按注释设置整理的标题与正文。
    ///   - amend: 改写最近一次提交。
    ///   - signOff: 追加 Signed-off-by 尾注。
    ///   - skipHooks: 跳过 pre-commit 与 commit-msg 钩子。
    ///   - frozenBaseline: 询问前冻结的提交与暂存基准；外部直接调用时于入口即时捕获。
    func confirmCommit(
        _ message: (subject: String, body: String),
        amend: Bool,
        signOff: Bool,
        skipHooks: Bool,
        frozenBaseline: FrozenCommitBaseline? = nil
    ) {
        let baseline = frozenBaseline ?? captureCommitBaseline(amend: amend)
        let operation: OperationDescriptor = amend ? .workingCopy(.amend) : .workingCopy(.commit)

        guard isCommitBaselineCurrent(baseline, amend: amend) else {
            reportStaleCommitBaseline(operation: operation)
            return
        }

        let requestOptions = (amend: amend, signOff: signOff, skipHooks: skipHooks)

        let action: (_ allowEmpty: Bool) -> Void = { [weak self] allowEmpty in
            guard let self, generation == baseline.requestGeneration, canWrite, !isCommitting else {
                return
            }

            guard isCommitBaselineCurrent(baseline, amend: amend) else {
                reportStaleCommitBaseline(operation: operation)
                return
            }

            enqueueCommit(
                message: message,
                options: requestOptions,
                allowEmpty: allowEmpty,
                baseline: baseline
            )
        }

        // 修补改写的是已有的提交，不是空提交。
        guard commitsEmpty, !amend else {
            action(false)
            return
        }

        confirmEmptyCommit(isSequence: false) {
            action(true)
        } alternate: { [weak self] in
            guard
                let self,
                generation == baseline.requestGeneration,
                context?.operation == baseline.expectedOperation,
                context?.progress?.theirs == baseline.expectedTheirs
            else {
                return
            }

            finishOperation("abort")
        }
    }

    /// 分配本次提交尝试标识并将提交操作交由仓库写队列执行或排队，按 `attemptID` 与冻结基准隔离状态回调。
    private func enqueueCommit(
        message: (subject: String, body: String),
        options: (amend: Bool, signOff: Bool, skipHooks: Bool),
        allowEmpty: Bool,
        baseline: FrozenCommitBaseline
    ) {
        // 提交被接受就进入提交中状态，排队期间同样锁住提交区；取消或跳过时仅按本次尝试标识恢复，草稿不变。
        let attemptID = beginCommitProgress()

        let accepted = performGit(
            { runner, _ in
                try await WorkingCopyOperations(runner: runner)
                    .commit(
                        subject: message.subject,
                        body: message.body,
                        amend: options.amend,
                        signOff: options.signOff,
                        skipHooks: options.skipHooks,
                        allowEmpty: allowEmpty,
                        expectedAmendHead: baseline.expectedAmendHead,
                        expectedIndexBaseline: baseline.expectedIndexBaseline,
                        verifyOperation: true,
                        expectedOperation: baseline.expectedOperation,
                        expectedTheirs: baseline.expectedTheirs
                    )
            },
            operation: options.amend ? .workingCopy(.amend) : .workingCopy(.commit),
            recordsActivity: false,
            undo: .reversible,
            success: { [weak self] in self?.finishSuccessfulCommit(restoring: baseline.restoringDraft) },
            available: {
                $0.canExecuteQueuedCommit(
                    attemptID: attemptID,
                    subject: message.subject,
                    amend: options.amend,
                    allowEmpty: allowEmpty,
                    expectedAmendHead: baseline.expectedAmendHead,
                    expectedIndexBaseline: baseline.expectedIndexBaseline,
                    verifyOperation: true,
                    expectedOperation: baseline.expectedOperation,
                    expectedTheirs: baseline.expectedTheirs
                )
            },
            withdrawn: { [weak self] _ in self?.endCommitProgress(attemptID: attemptID) },
            started: { [weak self] in self?.endCommitProgressAfterWriting(attemptID: attemptID) }
        )

        if !accepted {
            endCommitProgress(attemptID: attemptID)
        }
    }

    /// 按编辑模式重置已经提交的信息并清除这次的提交选项，结束提交后的锁定。
    ///
    /// 修补回到进入修补前的普通草稿；普通提交与合并收尾清空，合并前的草稿不再恢复。
    func resetCommittedMessage() {
        commitResetTask?.cancel()
        commitResetTask = nil
        engineHandle.resetCommittedMessage()
        syncCommitDraftFromEngine()
    }

    /// 采用 Git 的 ours / theirs 语义，界面用两侧的引用名说明。
    func resolve(_ entries: [StatusEntry], theirs: Bool) {
        performGit(
            { runner, _ in
                try await WorkingCopyOperations(runner: runner).resolve(entries, theirs: theirs)
            },
            operation: .workingCopy(.resolveConflict(theirs ? theirsLabel : oursLabel)),
            recordsActivity: false,
            available: { $0.canResolve(entries) }
        )
    }

    /// 横幅仅暴露当前操作的收尾动作。
    func finishOperation(_ action: String) {
        guard let operation = context?.operation else { return }

        let descriptor: OperationDescriptor =
            switch action {
            case "abort": .workingCopy(.abortOperation)
            case "skip": .workingCopy(.skipOperation)
            default: .workingCopy(.continueOperation)
            }

        performGit(
            { runner, _ in
                try await WorkingCopyOperations(runner: runner).finish(operation, action: action)
            },
            operation: descriptor,
            recordsActivity: false
        )
    }

    /// 用信息框里编辑后的信息继续序列；注释行先按 Editor 设置询问或删除。
    ///
    /// 这一步没有任何改动且信息非空时，按警告设置先确认保留空提交还是跳过这一步。
    func continueSequence() {
        guard canWrite, let operation = context?.operation else { return }

        let baseline = captureSequenceBaseline(operation: operation)

        guard isSequenceBaselineCurrent(baseline) else {
            reportStaleCommitBaseline(operation: .workingCopy(.continueOperation))
            return
        }

        prepareCommitMessage { [weak self] message in
            guard let self, generation == baseline.requestGeneration else { return }

            guard isSequenceBaselineCurrent(baseline) else {
                reportStaleCommitBaseline(operation: .workingCopy(.continueOperation))
                return
            }

            let parts = CommitMessage.parts(of: message)
            confirmContinueSequence(parts, baseline: baseline)
        }
    }

    /// 第一行成为标题，正文保留内部换行。
    func setMessage(_ message: String) {
        engineHandle.setCommitMessageFromText(message)
        syncCommitDraftFromEngine()
    }
}

// MARK: - FrozenCommitBaseline

/// 发起提交或修补前冻结的工作区、目标提交与操作上下文基准。
struct FrozenCommitBaseline {
    /// 发起提交时的仓库会话代次。
    let requestGeneration: Int

    /// 修补模式锁定的目标 `HEAD` 哈希；非修补模式为 `nil`。
    let expectedAmendHead: String?

    /// 发起提交时冻结的规范暂存索引基准指纹。
    let expectedIndexBaseline: String?

    /// 修补成功后恢复的普通提交草稿；非修补模式为 `nil`。
    let restoringDraft: (subject: String, body: String)?

    /// 发起提交时正在进行的仓库操作类型。
    let expectedOperation: RepositoryOperationState?

    /// 发起提交时进行中操作的对方提交哈希（如 `MERGE_HEAD`）；无进行中操作或无对方提交时为 `nil`。
    let expectedTheirs: String?
}

// MARK: - FrozenSequenceBaseline

/// 继续序列前冻结的操作步骤、`HEAD` 与暂存索引基准。
struct FrozenSequenceBaseline {
    /// 发起继续时的仓库会话代次。
    let requestGeneration: Int

    /// 发起继续时正在进行的序列操作类型。
    let operation: RepositoryOperationState

    /// 发起继续时的当前步骤序号。
    let expectedStep: Int?

    /// 发起继续时正在应用的对方提交哈希。
    let expectedTheirs: String?

    /// 发起继续时的 `HEAD` 哈希。
    let expectedHead: String?

    /// 发起继续时冻结的规范暂存索引基准指纹。
    let expectedIndexBaseline: String?
}

extension RepositorySession {
    /// 捕获当前用户所见工作区的提交目标、暂存索引基准、修补恢复草稿与进行中操作状态。
    private func captureCommitBaseline(amend: Bool) -> FrozenCommitBaseline {
        // 修补成功后回到的普通草稿：还在修补里时是进入修补前存下的，⌥ 快速修补已经退出时就是信息框里恢复的内容。
        let draft = amend
            ? (
                engineHandle.amendRestorationDraft().map { ($0.subject, $0.body) }
                    ?? originalDraft
                    ?? (commitSubject, commitBody)
            )
            : nil

        return FrozenCommitBaseline(
            requestGeneration: generation,
            expectedAmendHead: amend ? status?.branch.oid : nil,
            expectedIndexBaseline: engineHandle.stagedIndexBaseline(),
            restoringDraft: draft,
            expectedOperation: context?.operation,
            expectedTheirs: context?.progress?.theirs
        )
    }

    /// 核对冻结的提交基准在当前会话快照下是否仍然有效。
    private func isCommitBaselineCurrent(_ baseline: FrozenCommitBaseline, amend: Bool) -> Bool {
        if amend {
            guard
                let expectedHead = baseline.expectedAmendHead,
                status?.branch.oid == expectedHead,
                isHeadAmendable
            else {
                return false
            }
        }

        guard
            let expectedIndex = baseline.expectedIndexBaseline,
            engineHandle.stagedIndexBaseline() == expectedIndex
        else {
            return false
        }

        return context?.operation == baseline.expectedOperation
            && context?.progress?.theirs == baseline.expectedTheirs
    }

    /// 捕获当前序列步骤、`HEAD` 与暂存索引基准。
    private func captureSequenceBaseline(operation: RepositoryOperationState) -> FrozenSequenceBaseline {
        FrozenSequenceBaseline(
            requestGeneration: generation,
            operation: operation,
            expectedStep: context?.progress?.step,
            expectedTheirs: context?.progress?.theirs,
            expectedHead: status?.branch.oid,
            expectedIndexBaseline: engineHandle.stagedIndexBaseline()
        )
    }

    /// 核对冻结的序列基准在当前会话快照下是否仍然有效。
    private func isSequenceBaselineCurrent(_ baseline: FrozenSequenceBaseline) -> Bool {
        guard let expectedIndex = baseline.expectedIndexBaseline else {
            return false
        }

        return context?.operation == baseline.operation
            && context?.progress?.step == baseline.expectedStep
            && context?.progress?.theirs == baseline.expectedTheirs
            && status?.branch.oid == baseline.expectedHead
            && engineHandle.stagedIndexBaseline() == expectedIndex
    }

    /// 确认是否需要空提交提示，并将序列继续请求连同冻结基准提交至写队列。
    private func confirmContinueSequence(
        _ message: (subject: String, body: String),
        baseline: FrozenSequenceBaseline
    ) {
        let perform: (_ allowEmpty: Bool) -> Void = { [weak self] allowEmpty in
            guard let self, generation == baseline.requestGeneration, canWrite else { return }

            guard isSequenceBaselineCurrent(baseline) else {
                reportStaleCommitBaseline(operation: .workingCopy(.continueOperation))
                return
            }

            performGit(
                { runner, _ in
                    try await WorkingCopyOperations(runner: runner).continueSequence(
                        baseline.operation,
                        subject: message.subject,
                        body: message.body,
                        allowEmpty: allowEmpty,
                        expectedHead: baseline.expectedHead,
                        expectedIndexBaseline: baseline.expectedIndexBaseline,
                        expectedTheirs: baseline.expectedTheirs
                    )
                },
                operation: .workingCopy(.continueOperation),
                recordsActivity: false,
                available: { $0.canWrite && $0.isSequenceBaselineCurrent(baseline) }
            )
        }

        // 信息为空时直接交给 Git，由它报告缺少提交信息。
        guard
            commitsEmpty,
            !message.subject.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        else {
            perform(false)
            return
        }

        confirmEmptyCommit(isSequence: true) {
            perform(true)
        } alternate: { [weak self] in
            guard
                let self,
                generation == baseline.requestGeneration,
                isSequenceBaselineCurrent(baseline)
            else {
                return
            }

            finishOperation("skip")
        }
    }

    /// 报告提交或序列基准已过期，要求用户核对最新状态后重新确认。
    private func reportStaleCommitBaseline(operation: OperationDescriptor) {
        guard let repository else { return }

        reportWriteFailure(
            WorkingCopyError.staleSnapshot,
            cancelled: false,
            operation: operation,
            note: nil,
            branch: status?.branch,
            in: repository
        )
    }

    /// 空提交按警告设置先确认；关掉警告时直接保留空提交，不记住中止或跳过的选择。
    ///
    /// - Parameters:
    ///   - isSequence: 序列中的一步，备选是跳过；否则备选是中止当前操作。
    ///   - commit: 保留空提交。
    ///   - alternate: 中止或跳过。
    private func confirmEmptyCommit(
        isSequence: Bool,
        commit: @escaping () -> Void,
        alternate: @escaping () -> Void
    ) {
        let warns = EngineSettings.load(from: engine.persistence).warnsEmptyCommit

        guard warns else {
            commit()
            return
        }

        onEmptyCommitPrompt?(EmptyCommitRequest(isSequence: isSequence, commit: commit, alternate: alternate))
    }

    /// 取出排在后面的下一个暂存请求；没有时结束暂存，之后的请求按仓库是否可写处理。仓库已切换时不再取。
    ///
    /// - Parameter request: 暂存开始时的仓库代数。
    private func nextStaging(_ request: Int) -> WorkingCopyStagingEngine.Request? {
        guard generation == request else { return nil }
        return engineHandle.staging.dequeueNext()
    }

    /// 暂存失败或被取消：结束暂存，排在后面的请求一并丢弃，它们的临时状态随之后的刷新撤回。
    ///
    /// - Parameter request: 暂存开始时的仓库代数。
    private func endStaging(_ request: Int) {
        guard generation == request else { return }
        engineHandle.staging.failOrCancel()
    }

    /// 排着的暂存在队列里被取消或轮到时没有执行：撤回目标状态，并进它的请求一并丢弃。
    ///
    /// - Parameter request: 暂存提交时的仓库代数。
    private func withdrawStaging(_ request: Int) {
        guard generation == request else { return }
        engineHandle.staging.withdraw()
    }
}
