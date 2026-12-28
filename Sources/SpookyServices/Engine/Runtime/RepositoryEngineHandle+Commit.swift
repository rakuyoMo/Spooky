import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Commit Drafts, Context, Conflicts & Configuration

extension RepositoryEngineHandle {
    /// 提交区与进行中操作状态的只读快照。
    public var commitState: HeadlessSessionCommitSnapshot {
        EngineFFI.fromFFI(ffi.commitState())
    }

    /// 仅含草稿与提交锁定标量的轻量只读快照。
    public var commitDraftState: HeadlessCommitDraftSnapshot {
        EngineFFI.fromFFI(ffi.commitDraftState())
    }

    /// 当前提交尝试的自增标识。
    // swiftformat:disable acronyms
    public var commitAttemptID: UInt64 {
        ffi.commitAttemptId()
    }

    // swiftformat:enable acronyms

    /// 状态快照已消除冲突、但尚未被上下文读取消解的冲突路径集合。
    public var pendingResolvedPaths: Set<String> {
        Set(ffi.pendingResolvedPaths())
    }

    /// 仓库生效的提交配置（若有）。
    public var commitConfiguration: CommitConfiguration? {
        ffi.commitConfiguration().map(CommitConfiguration.init(ffi:))
    }

    /// 本机 `git-svn` 远端列表与待核对发布远端名。
    // swiftformat:disable acronyms
    public var svnRemotesState: (remotes: [SVNRemote], pendingRemote: String?) {
        let state = ffi.svnRemotesState()
        return (state.svnRemotes.map(EngineFFI.fromFFI), state.pendingSvnRemote)
    }

    // swiftformat:enable acronyms

    /// 当前 HEAD 是否为可修补的提交。
    public var isHeadAmendable: Bool {
        ffi.isHeadAmendable()
    }

    /// 提交区当前是否允许开启修补。
    public var canAmend: Bool {
        ffi.canAmend()
    }

    /// 提交区当前是否允许发起提交。
    public var canCommit: Bool {
        ffi.canCommit()
    }

    /// 进行中操作里所有已解决的冲突文件路径集合。
    public var resolvedConflictPaths: Set<String> {
        Set(ffi.resolvedConflictPaths())
    }

    /// 进行中操作里已解决且当前不再冲突的文件数量。
    public var resolvedConflictCount: Int {
        Int(ffi.resolvedConflictCount())
    }

    /// “只看冲突” 过滤模式下的可见路径集合；没有进行中操作或无冲突时为 `nil`。
    public var conflictPaths: Set<String>? {
        ffi.conflictPaths().map(Set.init)
    }

    /// 当前工作区是否干净（未读出快照时为 `false`）。
    public var isWorkingCopyClean: Bool {
        ffi.isWorkingCopyClean()
    }

    /// 当前操作提交或继续是否会创建空提交。
    public var commitsEmpty: Bool {
        ffi.commitsEmpty()
    }

    /// 提交区主按钮是否继续当前序列。
    public var continuesSequence: Bool {
        ffi.continuesSequence()
    }

    /// 工作区是否显示提交区。
    public var showsCommitArea: Bool {
        ffi.showsCommitArea()
    }

    /// 横幅是否显示 Skip 按钮。
    public var offersSkip: Bool {
        ffi.offersSkip()
    }

    /// 提交区展示的生效提交人。
    public var committer: (name: String, email: String) {
        let identity = ffi.committer()
        return (identity.name, identity.email)
    }

    // swiftformat:disable acronyms

    /// 排队的提交轮到执行时核对本次尝试标识、暂存索引基准、可选进行中操作上下文及当前工作区前置条件是否依然满足。
    public func canExecuteQueuedCommit(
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
        ffi.canExecuteQueuedCommit(
            attemptId: attemptID,
            subject: subject,
            amend: amend,
            allowEmpty: allowEmpty,
            expectedAmendHead: expectedAmendHead,
            expectedIndexBaseline: expectedIndexBaseline,
            verifyOperation: verifyOperation,
            expectedOperation: expectedOperation?.ffiValue,
            expectedTheirs: expectedTheirs
        )
    }

    // swiftformat:enable acronyms

    /// 更新提交标题与正文草稿。
    public func setCommitMessage(subject: String, body: String) {
        ffi.setCommitMessage(subject: subject, body: body)
    }

    /// 从完整提交文本拆分并更新标题与正文草稿。
    public func setCommitMessageFromText(_ message: String) {
        ffi.setCommitMessageFromText(message: message)
    }

    /// 从窗口视图缓存切回仓库时恢复提交草稿与修补模式状态。
    public func restoreCommitDraft(
        subject: String,
        body: String,
        amend: Bool,
        originalDraft: HeadlessCommitDraft?
    ) {
        ffi.restoreCommitDraft(
            subject: subject,
            body: body,
            amend: amend,
            originalDraft: originalDraft.map(EngineFFI.toFFI)
        )
    }

    /// 设置本次提交是否跳过提交钩子。
    public func setSkipHooks(_ skip: Bool) {
        ffi.setSkipHooks(skip: skip)
    }

    /// 切换修补模式。
    @discardableResult
    public func setAmend(_ enabled: Bool) -> Bool {
        ffi.setAmend(enabled: enabled)
    }

    /// 启动上下文读取前记录当前代次与待消解冲突路径快照。
    package func beginContextRead() -> (generation: Int, pendingResolvedPaths: Set<String>) {
        let ticket = ffi.beginContextRead()
        return (Int(ticket.generation), Set(ticket.pendingResolvedPaths))
    }

    /// 应用读取到的进行中上下文。
    @discardableResult
    package func applyContext(
        requestGeneration: Int,
        coveredResolved: Set<String>,
        context: FfiWorkingCopyContext
    ) -> Bool {
        guard requestGeneration >= 0 else { return false }

        return ffi.applyContext(
            requestGeneration: UInt64(requestGeneration),
            coveredResolved: Array(coveredResolved),
            context: context
        )
    }

    /// 取出修补成功后需要恢复的普通草稿。
    public func amendRestorationDraft() -> HeadlessCommitDraft? {
        ffi.amendRestorationDraft().map(EngineFFI.fromFFI)
    }

    /// 开始一次提交尝试，返回递增后的 `commitAttemptID`。
    @discardableResult
    public func beginCommitting() -> UInt64 {
        ffi.beginCommitting()
    }

    // swiftformat:disable acronyms

    /// 在匹配当前提交尝试时显示提交转圈进度。
    @discardableResult
    public func showCommitProgress(attemptID: UInt64) -> Bool {
        ffi.showCommitProgress(attemptId: attemptID)
    }

    /// 仅当 `attemptID` 匹配当前提交尝试时结束提交中状态。
    @discardableResult
    public func endCommittingIfMatches(attemptID: UInt64) -> Bool {
        ffi.endCommittingIfMatches(attemptId: attemptID)
    }

    // swiftformat:enable acronyms

    /// 结束当前提交中状态并隐藏转圈进度。
    public func endCommitting() {
        ffi.endCommitting()
    }

    /// 提交成功后立即停止转圈并进入延迟重置窗口。
    public func beginSuccessfulCommitReset(restoringDraft: HeadlessCommitDraft?) {
        ffi.beginSuccessfulCommitReset(restoringDraft: restoringDraft.map(EngineFFI.toFFI))
    }

    /// 重置已提交信息并结束等待重置锁定。
    public func resetCommittedMessage() {
        ffi.resetCommittedMessage()
    }

    /// 若正处于提交成功后等待重置窗口，在捕获视图状态前立即完成重置。
    @discardableResult
    public func finalizePendingCommitReset() -> Bool {
        ffi.finalizePendingCommitReset()
    }

    /// 按托管提交配置与注释设置生成提交信息处理计划。
    public func prepareCommitMessagePlan(
        message: String? = nil,
        warnsComments: Bool,
        stripsComments: Bool
    ) -> HeadlessCommitMessagePlan {
        EngineFFI.fromFFI(
            ffi.prepareCommitMessagePlan(
                message: message,
                warnsComments: warnsComments,
                stripsComments: stripsComments
            )
        )
    }

    /// 返回我方的结构化冲突来源标识。
    public func oursLabel(references: [RepositoryReference]) -> ConflictSideLabel {
        EngineFFI.fromFFI(ffi.oursLabel(references: references.map(EngineFFI.toFFI)))
    }

    /// 返回对方的结构化冲突来源标识。
    public func theirsLabel(references: [RepositoryReference]) -> ConflictSideLabel {
        EngineFFI.fromFFI(ffi.theirsLabel(references: references.map(EngineFFI.toFFI)))
    }

    /// 判断给定完整引用是否为当前仓库中 `git-svn` 维护的跟踪引用。
    public func isSVNTrackingReference(_ reference: String) -> Bool {
        ffi.isSvnTrackingReference(reference: reference)
    }

    /// 校验会话代次后写入生效提交配置。
    @discardableResult
    public func applyCommitConfiguration(requestGeneration: Int, config: CommitConfiguration) -> Bool {
        guard requestGeneration >= 0 else { return false }

        return ffi.applyCommitConfiguration(
            requestGeneration: UInt64(requestGeneration),
            config: EngineFFI.toFFI(config)
        )
    }

    /// 校验会话代次后写入本机 `git-svn` 远端配置与待核对发布远端。
    @discardableResult
    public func applySVNRemotes(
        requestGeneration: Int,
        remotes: [SVNRemote],
        pendingRemote: String?
    ) -> Bool {
        guard requestGeneration >= 0 else { return false }

        return ffi.applySvnRemotes(
            requestGeneration: UInt64(requestGeneration),
            remotes: remotes.map(EngineFFI.toFFI),
            pendingRemote: pendingRemote
        )
    }

    /// 异步读取仓库提交配置并按 `generation` 隔离写回句柄。
    @discardableResult
    package func loadCommitConfiguration(runner: FfiGitRunner, cancelToken: FfiCancelToken) async -> Bool {
        await ffi.loadCommitConfiguration(runner: runner, cancelToken: cancelToken)
    }

    /// 异步读取本机 `git-svn` 远端配置与待核对发布标记并按 `generation` 隔离写回句柄。
    @discardableResult
    package func loadSVNRemotes(runner: FfiGitRunner, cancelToken: FfiCancelToken) async -> Bool {
        await ffi.loadSvnRemotes(runner: runner, cancelToken: cancelToken)
    }
}
