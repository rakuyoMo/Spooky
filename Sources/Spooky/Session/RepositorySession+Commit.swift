import Foundation
import SpookyMacAdapters
import SpookyServices

// MARK: - CommentHandling

/// 提交信息里注释行的处理方式。
enum CommentHandling {
    /// 注释行原样提交。
    case keep

    /// 提交前去掉注释行。
    case remove
}

// MARK: - Commit Experience

extension RepositorySession {
    /// 未解决冲突期间不允许提交或修补。
    var conflictCount: Int {
        _ = engineStateRevision
        return engineHandle.workingCopySummary.conflictCount
    }

    /// 有标题、有暂存改动或可修补的 HEAD 时允许提交；合并可产生空树差异，进行中的操作没有任何改动时确认后建空提交。
    /// 上一次提交已被接受、还在排队或执行时不再接受新的提交。
    var canCommit: Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        return engineHandle.canCommit
    }

    /// 提交区可以打开修补：可写，且 HEAD 是可以修补的提交。
    var canAmend: Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        return engineHandle.canAmend
    }

    /// HEAD 是可以修补的提交：已有提交，且没有进行中的操作，或交互式变基停在 edit 步等待修补当前 HEAD；与此刻能否写入无关。
    ///
    /// edit 停顿里 HEAD 是停下的提交、它的修补结果或停顿中新建的提交时可以修补；
    /// 撤下停下的提交后 HEAD 回到它的父提交，那是用户没有选中的提交，不能修补。
    var isHeadAmendable: Bool {
        _ = engineStateRevision
        return engineHandle.isHeadAmendable
    }

    /// 提交区显示的提交人：仓库所在机器上生效的 `user.name` 与 `user.email`；没有配置或还没读到时为空。
    var committer: (name: String, email: String) {
        _ = engineStateRevision
        return engineHandle.committer
    }

    /// 排队的提交轮到执行时核对本次尝试仍有效、暂存索引基准未漂移、可选进行中操作上下文匹配且工作区前置条件（含修补目标 HEAD）未失效。
    func canExecuteQueuedCommit(
        attemptID: UInt64,
        subject: String,
        amend: Bool,
        allowEmpty: Bool,
        expectedAmendHead: String?,
        expectedIndexBaseline: String? = nil,
        verifyOperation: Bool = false,
        expectedOperation: RepositoryOperationState? = nil,
        expectedTheirs: String? = nil
    ) -> Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        return engineHandle.canExecuteQueuedCommit(
            attemptID: attemptID,
            subject: subject,
            amend: amend,
            allowEmpty: allowEmpty,
            expectedAmendHead: expectedAmendHead,
            expectedIndexBaseline: expectedIndexBaseline,
            verifyOperation: verifyOperation,
            expectedOperation: expectedOperation,
            expectedTheirs: expectedTheirs
        )
    }

    /// 读取提交配置；读取失败时保留上一次的结果，断线由同一次刷新的其它读取报告。
    func loadCommitConfiguration() {
        guard configurationTask == nil, let runner else { return }

        let request = generation
        let handle = engineHandle
        let operations = WorkingCopyOperations(runner: runner)

        configurationTask = Task { [weak self] in
            let updated = try? await operations.withWorkingCopyFFI { token in
                await handle.loadCommitConfiguration(runner: runner.ffi, cancelToken: token)
            }

            guard let self, generation == request else { return }

            configurationTask = nil

            guard !Task.isCancelled else { return }

            if updated ?? false {
                syncCommitConfigurationFromEngine()
            }
        }
    }

    /// 提交已被接受（立即执行或排进队列）：提交区随即锁住，过了 `commitProgressDelay` 仍未结束才显示转圈。
    @discardableResult
    func beginCommitProgress() -> UInt64 {
        commitProgressTask?.cancel()
        commitProgressTask = nil

        let delay = commitProgressDelay
        let attemptID = engineHandle.beginCommitting()
        syncCommitDraftFromEngine()

        commitProgressTask = Task { [weak self] in
            try? await Task.sleep(for: delay)

            guard let self, !Task.isCancelled else { return }

            if engineHandle.showCommitProgress(attemptID: attemptID) {
                syncCommitDraftFromEngine()
            }
        }

        return attemptID
    }

    /// 提交开始执行后调用：写操作结束时不论成败，仅在仍匹配本次尝试时结束提交状态。
    func endCommitProgressAfterWriting(attemptID: UInt64) {
        let write = writeTask

        // 失败与取消没有成功回调，等写操作结束后收起；这期间已经开始的下一次提交不受影响。
        Task { [weak self] in
            await write?.value

            guard let self else { return }

            endCommitProgress(attemptID: attemptID)
        }
    }

    /// 仅当 `attemptID` 仍匹配当前提交尝试时结束提交中状态并停止转圈，防止过期回调清掉新尝试。
    func endCommitProgress(attemptID: UInt64) {
        guard engineHandle.endCommittingIfMatches(attemptID: attemptID) else { return }

        commitProgressTask?.cancel()
        commitProgressTask = nil
        syncCommitDraftFromEngine()
    }

    /// 结束提交中状态并停止转圈；还没到显示转圈的时间就结束的提交不会再显示。
    func endCommitProgress() {
        commitProgressTask?.cancel()
        commitProgressTask = nil
        engineHandle.endCommitting()
        syncCommitDraftFromEngine()
    }

    /// 提交成功：立即停止转圈、收起正文并把焦点交给文件列表；过了 `commitResetDelay` 再按编辑模式重置信息，其间提交区保持锁定。
    ///
    /// - Parameter draft: 修补时进入修补前的普通草稿，重置时恢复它；普通提交与合并收尾为 nil，重置时清空。
    func finishSuccessfulCommit(restoring draft: (subject: String, body: String)?) {
        commitProgressTask?.cancel()
        commitProgressTask = nil
        engineHandle.beginSuccessfulCommitReset(
            restoringDraft: draft.map { HeadlessCommitDraft(subject: $0.subject, body: $0.body) }
        )
        syncCommitDraftFromEngine()
        collapsesCommitBody = true
        fileListFocusRequest += 1

        let delay = commitResetDelay
        commitResetTask = Task { [weak self] in
            try? await Task.sleep(for: delay)

            guard let self, !Task.isCancelled else { return }

            resetCommittedMessage()
        }
    }

    /// 切换或关闭仓库时清空提交配置与只对本仓库有效的提交选项。
    func resetCommitConfiguration() {
        configurationTask?.cancel()
        configurationTask = nil
        commitConfiguration = nil

        withEngineSync {
            skipHooks = false
        }
        engineHandle.setSkipHooks(false)
        bumpEngineRevision()
    }

    /// 补全的候选：提交取自 HEAD 起的最近历史，文件取自当前工作区状态，Issue 取自远端对应账号的托管服务；读取失败或没有账号时没有候选。
    func completions(for trigger: CompletionTrigger) async -> [CommitCompletion] {
        guard let runner else {
            return []
        }

        switch trigger {
        case .issue:
            let issues = await pullRequests.openIssues(runner: runner, upstreamRemote: headBranch?.upstreamRemote)
            return CommitCompletion.matches(for: trigger, commits: [], paths: [], issues: issues)

        // 只列已暂存的文件，输入文字后同样只在这些文件里匹配
        case .file:
            let staged = status?.entries.filter(\.hasStagedChanges).map(\.path) ?? []
            return CommitCompletion.matches(for: trigger, commits: [], paths: staged)

        case .commit, .fixup:
            guard let head = status?.branch.oid else {
                return []
            }

            let commits = (try? await RepositoryHistory(runner: runner).page(roots: [head], limit: 100).commits) ?? []
            return CommitCompletion.matches(for: trigger, commits: commits, paths: [])
        }
    }

    /// 选用身份档案：先说明会改写哪台机器上哪个仓库的哪些配置，确认后写入仓库的本地配置。
    func applyProfile(_ profile: UserProfile) {
        guard canWrite, let repository else { return }

        let request = generation

        onConfirm?(ConfirmationRequest(
            prompt: .applyProfile(hasSigningKey: profile.signingKey != nil, location: repository)
        ) { [weak self] in
            guard let self, generation == request else { return }

            performGit(
                { runner, _ in
                    try await WorkingCopyOperations(runner: runner)
                        .applyIdentity(name: profile.name, email: profile.email, signingKey: profile.signingKey)
                },
                operation: .settings(.applyProfile),
                recordsActivity: false,
                touchesWorkingCopy: false
            )
        })
    }

    /// 把身份档案的姓名与邮箱写进仓库所在机器上的全局 Git 配置；先确认，说明写在哪台机器、影响哪些仓库。
    func applyGlobalProfile(_ profile: UserProfile) {
        guard canWrite, let repository else { return }

        let request = generation

        onConfirm?(ConfirmationRequest(
            prompt: .setGlobalUser(host: repository.host)
        ) { [weak self] in
            guard let self, generation == request else { return }

            performGit(
                { runner, _ in
                    try await WorkingCopyOperations(runner: runner)
                        .applyGlobalIdentity(name: profile.name, email: profile.email)
                },
                operation: .settings(.setGlobalUser),
                recordsActivity: false,
                touchesWorkingCopy: false
            )
        })
    }

    /// 按注释设置整理提交信息，确定后回调；需要用户决定注释行时先询问，取消则不回调。
    ///
    /// 注释行按 Editor 设置询问、删除或保留，去掉注释后为空时只能保留注释提交。
    ///
    /// - Parameter message: 要整理的信息；为 nil 时整理提交区的当前草稿，改写提交信息时传入编辑后的信息。
    func prepareCommitMessage(_ message: String? = nil, _ completion: @escaping (String) -> Void) {
        let settings = EngineSettings.load(from: engine.persistence)
        let plan = engineHandle.prepareCommitMessagePlan(
            message: message,
            warnsComments: settings.warnsCommitComments,
            stripsComments: settings.stripsCommitComments
        )

        switch plan {
        case .ready(let text):
            completion(text)

        case .needsPrompt(let stripped, let original, let strippedIsEmpty):
            onCommentPrompt?(strippedIsEmpty) { completion($0 == .remove ? stripped : original) }
        }
    }
}
