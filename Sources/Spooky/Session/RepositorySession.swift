import Foundation
import Observation
import os
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - RepositorySession

/// 一个窗口的仓库读取状态，异步刷新失败时保留完整的上一份快照。
@MainActor
@Observable
final class RepositorySession {
    /// 写操作、刷新失败与重连核对的日志；只记操作名与错误类别，不记路径和 Git 输出。
    private nonisolated static let logger = Logger(subsystem: "com.rakuyo.spooky", category: "RepositorySession")

    /// 历史和引用与工作区共用一个窗口生命周期。
    let history: RepositoryHistoryState

    /// 储藏列表、选择与储藏详情。
    let stashes: RepositoryStashState

    /// Reflog 的记录、所看的引用、搜索与详情。
    let reflog: RepositoryReflogState

    /// 文件历史的时间线、筛选与详情。
    let fileHistory: FileHistoryState

    /// 文件原文与逐行追溯。
    let fileContent: FileContentState

    /// 历史列表与提交详情里校验过的提交签名。
    let signatures: CommitSignatureStore

    /// 历史详情里两个版本的比较。
    let comparison: RevisionComparisonState

    /// 分支整理视图的基准、比较与筛选。
    let branchesReview: BranchesReviewState

    /// 子模块清单、工作区概况与父仓库位置。
    let submodules: RepositorySubmoduleState

    /// 工作树清单。
    let worktrees: RepositoryWorktreeState

    /// 嵌套仓库清单。
    let nestedRepositories: RepositoryNestedRepositoryState

    /// 托管服务上的请求列表与所选请求的详情。
    let pullRequests: RepositoryPullRequestState

    /// 服务器仓库与工作树在这台 Mac 上的挂载位置。
    let mounts: RepositoryMountState

    /// 当前会话内各只读 Diff 视图共享的有界 LRU 渲染与图片缓存。
    @ObservationIgnored
    let readOnlyDiffCache = ReadOnlyDiffCache()

    /// 窗口负责呈现导出、保存补丁与比较版本的对话框。
    var onRevisionRequest: ((RevisionRequest) -> Void)? = nil

    /// 当前工作区身份。
    private(set) var repository: RepositoryLocation? = nil

    /// 最近一次成功读取的状态。
    var status: WorkingCopyStatus? = nil

    /// 服务器连接状态，本机仓库为 nil；从已连上变为没连上时，这个仓库排着的写操作全部取消。
    var connectionState: RemoteConnectionState? = nil {
        didSet {
            guard !isSyncingFromEngine else { return }
            connectionStateChanged(from: oldValue)
        }
    }

    /// 服务器上有可用的废纸篓，由连接体检找到；本机仓库不用这一项。
    var serverHasTrash = false

    /// 写操作断线后的仓库核对结果。
    private(set) var recovery: RemoteRecoverySnapshot? = nil

    /// 断线中断、等待重连核对的写操作。
    private(set) var interruptedWrite: InterruptedWrite? = nil

    /// 写操作期间所有写入口共用锁定状态。
    var isWriting = false

    /// 占用工作区的写操作执行期间，工作区换成的整页进度；其它写操作与没有写操作时为 nil。
    var workspaceProgress: WorkspaceProgress? = nil

    /// 标题草稿，失败时保留。
    var commitSubject = "" {
        didSet { handleCommitSubjectDidSet(from: oldValue) }
    }

    /// 正文草稿，失败时保留。
    var commitBody = "" {
        didSet { handleCommitBodyDidSet(from: oldValue) }
    }

    /// 显式修补选项。
    var amend = false

    /// Git 返回的身份和进行中操作。
    var context: WorkingCopyContext? = nil

    /// 本机仓库的 SVN 远端与路径映射。
    var svnRemotes: [SVNRemote] = []

    /// 有上一次发布记录时，对应的 SVN 远端名称。
    var pendingSVNRemote: String? = nil

    /// 仓库刷新时读取 SVN 配置的任务。
    @ObservationIgnored
    var svnReadTask: Task<Void, Never>?

    /// 读取用户即将确认的 SVN 发布目标与范围。
    @ObservationIgnored
    var svnPlanTask: Task<Void, Never>?

    /// 进行中的操作里刚解决、上下文还没重读到的冲突文件：解决先出现在状态里，resolve-undo 记录随之后读到的上下文才有。
    var pendingResolvedPaths: Set<String> = []

    /// 当前文件的补丁快照。
    var diffSnapshot: DiffSnapshot? = nil

    /// 当前文件和暂存侧的行选择，不进入偏好或窗口恢复。
    let diffSelections: DiffSelectionStore

    /// 已观察的有效主题和着色选项。
    @ObservationIgnored
    var diffSelectionAppearance: DiffSelectionAppearance? = nil

    /// 当前显示哪一侧改动，切侧立即隔离旧行选择。
    var diffSide = DiffSide.unstaged {
        didSet { handleDiffSideDidSet(from: oldValue) }
    }

    /// 最近一次读取的 Diff 是哪一侧；暂存侧变化时据此判断这一侧是否已经在读。
    @ObservationIgnored
    var loadedDiffSide: DiffSide? = nil {
        didSet { if !isSyncingFromEngine, loadedDiffSide != oldValue { engineHandle.setLoadedDiffSide(loadedDiffSide) } }
    }

    /// 大 Diff 放行只对当前文件有效。
    var showsLargeDiff = false {
        didSet { if !isSyncingFromEngine, showsLargeDiff != oldValue { engineHandle.setShowsLargeDiff(showsLargeDiff) } }
    }

    /// Diff 底栏的显示整个文件开关，只属于本窗口的工作区视图，不写偏好。
    var diffShowsEntireFile = false {
        didSet { if
            !isSyncingFromEngine,
            diffShowsEntireFile != oldValue { engineHandle.setDiffShowsEntireFile(diffShowsEntireFile) }
        }
    }

    /// Diff 加载中仍保留旧内容。
    var isLoadingDiff = false {
        didSet { if !isSyncingFromEngine, isLoadingDiff != oldValue { engineHandle.setIsLoadingDiff(isLoadingDiff) } }
    }

    /// Diff 失败显示在详情中，并保留可复制原文。
    var diffFailure: CoreFailure? = nil

    /// 点击勾选框后的临时状态，刷新成功或失败后由 `engineHandle.staging` 自动撤回。
    private(set) var stagingOverrides: [StatusRowID: Bool] = [:]

    /// 本会话的暂存排在队列里或正在执行；由 `engineHandle.staging` 增量事件同步。
    private(set) var staging = StagingPhase.idle

    /// 暂存排队或执行期间收到的请求，在同一个写操作里依次执行；失败或取消时一并丢弃。
    var queuedStaging: [WorkingCopyStagingEngine.Request] { engineHandle.staging.queued }

    /// 列表多选使用的稳定标识。
    var selectedIDs: Set<StatusRowID> = [] {
        didSet { handleSelectedIDsDidSet(from: oldValue) }
    }

    /// 请求聚焦提交标题：主菜单，以及在正文里按 ⇧Tab。
    var commitFocusRequest = 0

    /// 请求聚焦提交正文：在文件列表里按 ⇧Tab。
    var commitBodyFocusRequest = 0

    /// 窗口快捷键只在编辑信息或按住 ⌥ 时提交。
    var isEditingCommitMessage = false

    /// 提交区使用的身份、签名、注释字符与钩子配置。
    var commitConfiguration: CommitConfiguration? = nil

    /// 读取提交配置的任务。
    var configurationTask: Task<Void, Never>? = nil

    /// 本次提交跳过 pre-commit 与 commit-msg 钩子，只对当前仓库有效。
    var skipHooks = false {
        didSet { if !isSyncingFromEngine, skipHooks != oldValue { engineHandle.setSkipHooks(skipHooks)
            bumpEngineRevision()
        } }
    }

    /// 提交成功后等待清空提交信息的任务；存在期间提交区保持锁定。
    var commitResetTask: Task<Void, Never>? = nil

    /// 提交成功后保留提交信息的时长；测试把它改长，在写操作收尾时稳定地看到等待中的状态。
    var commitResetDelay = Duration.milliseconds(300)

    /// 提交命令开始到它成功、失败或取消之间为真；只由提交置位，暂存、丢弃等其它写操作不影响。
    var isCommitting = false

    /// 提交超过 `commitProgressDelay` 仍未结束时为真，提交区据此在按钮旁转圈。
    var showsCommitProgress = false

    /// 提交开始后多久才显示转圈，提前结束的提交不会闪现；测试把它改短或改长，稳定地看到两种状态。
    var commitProgressDelay = Duration.seconds(1)

    /// 等待显示转圈的任务；只属于正在进行的这次提交。
    @ObservationIgnored
    var commitProgressTask: Task<Void, Never>? = nil

    /// 提交成功后收起正文区，钉住时也收起；信息框再次获得焦点时取消。
    var collapsesCommitBody = false

    /// 提交成功后请求工作区文件列表成为第一响应者。
    var fileListFocusRequest = 0

    /// 窗口询问注释行的处理方式；参数为去掉注释后信息是否为空，用户取消时不回调。
    var onCommentPrompt: ((Bool, @escaping (CommentHandling) -> Void) -> Void)? = nil

    /// 窗口以确认版对话框请用户确认，对话框关闭后才执行操作；带 “Do not ask me again” 时勾选并确认由窗口关掉这项确认。
    var onConfirm: ((ConfirmationRequest) -> Void)? = nil

    /// 进行中的操作没有任何改动时，窗口确认是否保留空提交。
    var onEmptyCommitPrompt: ((EmptyCommitRequest) -> Void)? = nil

    /// 窗口在重连核对完成后向用户报告中断写入的结果；没有新的核对时表示写入没有开始。
    var onRecovery: ((InterruptedWrite, RemoteRecoverySnapshot?) -> Void)? = nil

    /// 写操作结束后通知应用刷新显示同一仓库的其它窗口。
    var onWriteFinished: ((RepositoryLocation) -> Void)? = nil

    /// 恢复的视图状态失效、回到 Working Copy 时，窗口据此重建主视图。
    var onViewReset: (() -> Void)? = nil

    /// 文件视图与提交详情的入口在内容区里切换主视图，窗口据此重建分栏。
    var onActiveViewChange: (() -> Void)? = nil

    /// 当前窗口的写操作任务。
    private(set) var writeTask: Task<Void, Never>? = nil

    /// 当前窗口正在执行的写操作登记，用于按对象身份精准取消指定写任务。
    @ObservationIgnored
    private(set) var activeWrite: RepositoryWrite? = nil

    /// 当前主视图；切换视图时清空搜索，过滤不会在看不到搜索框内容的视图里生效。
    var activeView = RepositoryView.workingCopy {
        didSet {
            if activeView != oldValue {
                searchText = ""
                history.clearSearch()
                history.clearFileSearch()
                branchesReview.clearSearch()
                pullRequests.comparison.clearAllSearch()
            }
        }
    }

    /// 工具栏搜索框的内容，过滤当前主视图的列表。
    var searchText = ""

    /// 仓库管理中选中的最近记录。
    var selectedRecentLocation: RepositoryLocation? = nil

    /// 是否正在刷新。
    var isRefreshing = false

    /// 是否正在验证要打开的目录。
    var isOpening = false

    /// 最近一次读取失败，供界面及测试检查。
    var failure: CoreFailure? = nil

    /// 窗口负责呈现错误 sheet。
    var onFailure: ((CoreFailure) -> Void)? = nil

    /// 窗口按它当前的显示处理读取仓库状态的失败，参数是原始错误与结构化核心错误。
    var onReadFailure: ((any Error, CoreFailure) -> Void)? = nil

    /// 窗口负责呈现储藏的对话框。
    var onStashRequest: ((StashRequest) -> Void)? = nil

    /// 窗口负责呈现改写操作的对话框与确认。
    var onRewriteRequest: ((RewriteRequest) -> Void)? = nil

    /// 当前刷新任务，关闭仓库时取消。
    var refreshTask: Task<Void, Never>? = nil

    /// 进入修补前保存的普通草稿，取消修补或修补成功后恢复；进入合并时丢弃。
    var originalDraft: (subject: String, body: String)? = nil

    /// 当前文件的读取任务。
    var diffTask: Task<Void, Never>? = nil

    /// 提交信息与进行中状态的读取任务。
    var contextTask: Task<Void, Never>? = nil

    /// 读取进行中状态期间收到的重读请求，本次结束后补做。
    var pendingContext = false

    /// 窗口负责呈现外部对比与合并工具的选择及确认对话框。
    @ObservationIgnored
    var externalToolPrompts = ExternalToolPrompts()

    /// 无头句柄状态修订号，供委托给 `engineHandle` 的计算属性建立 `@Observable` 追踪。
    var engineStateRevision = 0

    /// 从 `engineHandle` 回填 `@Observable` 属性期间置位，屏蔽 `didSet` 反向写回。
    @ObservationIgnored
    var isSyncingFromEngine = false

    /// 底层无头仓库引擎句柄，管理本机文件监听、增量事件流与显式关闭生命周期。
    @ObservationIgnored
    let engineHandle: RepositoryEngineHandle

    /// 注入状态源的测试不额外访问真实仓库。
    let loadsRepositoryDetails: Bool

    /// 测试注入隔离配置，生产环境按仓库位置取得共享执行器。
    let makeRunner: @Sendable (RepositoryLocation) -> GitRunner

    /// 窗口是否活跃，决定状态轮询频率。
    var isActive = true

    /// 远端状态轮询任务。
    var pollingTask: Task<Void, Never>? = nil

    /// 连接状态订阅任务。
    var connectionTask: Task<Void, Never>? = nil

    /// 自动重连任务，重复断线事件共用一次重连。
    var reconnectTask: Task<Void, Never>? = nil

    /// 自动重连两次尝试之间的等待；Show in Finder 或 Reconnect 要立即连接时提前结束它。
    @ObservationIgnored
    var reconnectDelay: Task<Void, Never>? = nil

    /// 等自动重连下一次结果的 Show in Finder；连上时得到 nil，没连上时得到失败。
    @ObservationIgnored
    var reconnectWaiters: [CheckedContinuation<CoreFailure?, Never>] = []

    /// 已显示 Diff 对应的工作区内容哈希，服务器轮询据此判断文件内容是否变化。
    var contentHash: (id: StatusRowID, hash: String?)? = nil {
        didSet { handleContentHashDidSet(from: oldValue) }
    }

    /// 本窗口打开过的仓库视图状态，切换回仓库时恢复。
    @ObservationIgnored
    private var viewStates = RepositoryViewStateCache()

    /// 当前仓库交给本机程序打开的文件副本，关闭仓库时删除。
    @ObservationIgnored
    private(set) var fileCache: RepositoryFileCache? = nil

    /// 工作区列表的显示模式，所有仓库共用一个选择。
    var listMode = WorkingCopyListMode.list

    /// 显示全部文件、被忽略与 assume-unchanged 文件时补充的清单。
    var workingTreeFiles = WorkingTreeFileListing()

    /// 补充清单的读取任务，关闭仓库时取消。
    @ObservationIgnored
    var workingTreeFilesTask: Task<Void, Never>? = nil

    /// 树形列表里单独选中的目录，右栏据此显示目录说明；选中文件时为 nil。
    var selectedDirectory: String? = nil

    /// 窗口负责呈现文件操作的参数表单与多按钮询问。
    var onFileRequest: ((WorkingCopyFileRequest) -> Void)? = nil

    /// 窗口负责呈现分支、标签与远端管理的对话框和询问。
    var onReferenceRequest: ((ReferenceRequest) -> Void)? = nil

    /// 打开另一个仓库，如子模块、父仓库或工作树；验证与窗口复用规则和打开其它仓库相同。
    var onOpenRepository: ((RepositoryLocation, RepositoryOpenTarget) -> Void)? = nil

    /// 在所选的终端程序里打开另一个位置，如工作树；服务器位置经 ssh 打开。
    var onOpenInTerminal: ((RepositoryLocation) -> Void)? = nil

    /// 窗口负责呈现同步、变基、安全强推与推送任意版本的对话框。
    var onSyncRequest: ((SyncDialogRequest) -> Void)? = nil

    /// 窗口负责呈现本地分支拖到远端分支时的 Push Branch 对话框。
    var onPushBranchRequest: ((PushBranchRequest) -> Void)? = nil

    /// 远端视图显示的远端名。
    var selectedRemote: String? = nil

    /// 快照读取边界，测试可控制响应顺序和失败。
    let loadStatus: @Sendable (RepositoryLocation) async throws -> WorkingCopyStatus

    /// 所属引擎决定会话与哪些窗口共享仓库服务。
    let engine: SpookyEngine

    /// 写操作与读取记进的 Activity 列表；测试注入自己的列表，不碰 App 内共享的那一份。
    let activities: RepositoryActivities

    /// 请求代数，阻止已取消的旧请求覆盖新仓库，与无头引擎句柄同步。
    var generation: Int { engineHandle.generation }

    /// 当前选中的文件行。
    var selectedID: StatusRowID? = nil {
        didSet { handleSelectedIDDidSet(from: oldValue) }
    }

    /// 对话框可读取同一执行器，保持本机凭据与测试隔离环境一致。
    var runner: GitRunner? { repository.map(makeRunner) }

    /// 创建窗口状态；生产环境的所有 Git 读取都经过核心命令层。
    ///
    /// - Parameter engine: 同一应用各窗口共享的仓库服务。
    init(
        makeRunner: (@Sendable (RepositoryLocation) -> GitRunner)? = nil,
        loadStatus: (@Sendable (RepositoryLocation) async throws -> WorkingCopyStatus)? = nil,
        engine: SpookyEngine = SpookyEngine()
    ) {
        let transport = engine.transport
        let presenter = engine.callbacks
        let makeRunner: @Sendable (RepositoryLocation) -> GitRunner = makeRunner ?? { location in
            var runner = GitRunner(location: location, transport: transport)
            runner.credentialHandler = { await presenter.respond(to: $0) }
            return runner
        }

        self.makeRunner = makeRunner
        self.loadStatus = loadStatus ?? { try await makeRunner($0).status(collapsesUntrackedDirectories: true) }
        let activities = engine.activities
        self.engine = engine
        let handle = engine.core.openRepositoryHandle()
        engineHandle = handle
        signatures = CommitSignatureStore(core: handle.signatures)
        history = RepositoryHistoryState(
            core: handle.history,
            suggestions: HistorySearchSuggestions(core: handle.suggestions)
        )
        comparison = RevisionComparisonState(core: handle.comparison)
        branchesReview = BranchesReviewState(core: handle.branchesReview)
        fileHistory = FileHistoryState(core: handle.fileHistory)
        fileContent = FileContentState(core: handle.fileContent)
        stashes = RepositoryStashState(core: handle.stashes)
        reflog = RepositoryReflogState(core: handle.reflog)
        submodules = RepositorySubmoduleState(core: handle.submodules)
        worktrees = RepositoryWorktreeState(core: handle.worktrees)
        nestedRepositories = RepositoryNestedRepositoryState(core: handle.nestedRepositories)
        diffSelections = DiffSelectionStore(core: handle.diffSelections)
        staging = handle.staging.phase
        stagingOverrides = handle.staging.overrides

        mounts = RepositoryMountState(
            transport: transport,
            persistence: engine.persistence,
            volumeObserver: engine.volumeObserver,
            callbackHandler: { await presenter.respond(to: $0) }
        )
        pullRequests = RepositoryPullRequestState(
            core: handle.pullRequests,
            activities: activities,
            accounts: engine.accounts,
            persistence: engine.persistence
        )
        self.activities = activities
        loadsRepositoryDetails = loadStatus == nil

        configureChildStates(handle: handle)
    }

    isolated deinit {
        engineHandle.close()
    }

}

// MARK: - Repository Display

extension RepositorySession {
    /// 切换工作区；同一仓库保留选区和视图，切回打开过的仓库时恢复它的视图状态。
    func display(_ repository: RepositoryLocation) {
        guard self.repository != repository else {
            return
        }

        close()
        self.repository = repository
        let runner = makeRunner(repository)
        fileCache = RepositoryFileCache(runner: runner)
        bindSignatures(for: runner)

        // 工作区列表用这个仓库记下的显示模式
        listMode = WorkingCopyListMode.stored(for: repository, persistence: engine.persistence)

        if repository.host == nil, loadsRepositoryDetails {
            engineHandle.open(repository) { [weak self] in
                self?.autoReload()
            }
        } else {
            engineHandle.open(repository)
        }

        // 正在显示的仓库也计入缓存上限，超出时淘汰最久未使用的仓库。
        let saved = viewStates.state(for: repository)
        viewStates.store(saved ?? RepositoryViewState(), for: repository)

        if let saved {
            restore(saved)
        }

        if repository.host != nil {
            observeConnection(repository)
            startPolling()
            loadLocalLocation()
        }

        bumpEngineRevision()
    }

    /// 订阅该仓库会话的无头增量事件流，供表现层或无头测试消费。
    func events() -> AsyncStream<RepositoryEngineEvent> {
        engineHandle.events()
    }
}

// MARK: - Lifecycle

extension RepositorySession {
    /// 结束当前读取并清空仓库，视图状态存入窗口缓存；关窗时一并释放引擎句柄。
    func close(releasingHandle: Bool = false) {
        // 提交后还没重置的信息属于已完成的提交，不能随视图状态存下来。
        commitResetTask?.cancel()
        commitResetTask = nil

        if engineHandle.finalizePendingCommitReset() {
            syncCommitDraftFromEngine()
        }

        if let repository {
            viewStates.store(captureViewState(), for: repository)

            // 本窗口排着的写操作随窗口关闭或换仓库取消，别的窗口提交的照常
            engine.writeQueue.closed(self, in: repository)
        }

        closeRepositoryViews()

        // 窗口仍在时保留句柄和订阅，供它下次打开仓库使用；关窗前先撤回暂存状态并经 `onChange` 同步
        if releasingHandle {
            engineHandle.staging.withdraw()
            engineHandle.close()
        } else {
            engineHandle.detachRepository()
        }

        fileCache?.removeAll()
        fileCache = nil
        readOnlyDiffCache.clear()
        workingTreeFilesTask?.cancel()
        workingTreeFilesTask = nil
        workingTreeFiles = WorkingTreeFileListing()
        selectedDirectory = nil
        writeTask?.cancel()
        diffTask?.cancel()
        contextTask?.cancel()
        writeTask = nil
        activeWrite = nil
        diffTask = nil
        contextTask = nil
        context = nil
        resetSVN()
        diffSnapshot = nil
        diffFailure = nil
        endCommitProgress()
        collapsesCommitBody = false
        isEditingCommitMessage = false
        resetCommitConfiguration()
        pollingTask?.cancel()
        connectionTask?.cancel()
        reconnectTask?.cancel()
        pollingTask = nil
        connectionTask = nil
        reconnectTask = nil

        // 等重连结果的 Show in Finder 随仓库关闭结束，之后取不到执行器
        resumeReconnectWaiters(with: nil)

        resetObservableEngineMirrorFields()

        refreshTask?.cancel()
        refreshTask = nil
        repository = nil
        status = nil
        selectedRecentLocation = nil
        failure = nil
        activeView = .workingCopy
        searchText = ""
        bumpEngineRevision()
    }

    /// 退出前取消本窗口的全部任务并等待结束，本机子进程与远端操作随之回收。
    func shutdown() async {
        let tasks = [
            writeTask,
            refreshTask,
            diffTask,
            contextTask,
            configurationTask,
            workingTreeFilesTask,
            svnReadTask,
            svnPlanTask,
            commitResetTask,
            commitProgressTask,
            pollingTask,
            connectionTask,
            reconnectTask,
            reconnectDelay,
        ]
        .compactMap { $0 }
        + history.activeTasks
        + stashes.activeTasks
        + reflog.activeTasks
        + submodules.activeTasks
        + worktrees.activeTasks
        + nestedRepositories.activeTasks
        + branchesReview.activeTasks
        + pullRequests.activeTasks
        close()

        for task in tasks {
            await task.value
        }

        engineHandle.close()
    }
}

// MARK: - Write Operations

extension RepositorySession {
    /// 等刷新全部结束，连同它带起的身份与引用读取：本机仓库的文件监听会在写入后另起刷新，其间要求的完整刷新排在它之后。
    /// 排队的写操作轮到时据此看到写入之后的状态。
    func waitForRefresh() async {
        while let task = refreshTask ?? contextTask ?? history.referenceTask {
            await task.value
        }

        await worktrees.waitForRefresh()
    }

    /// 写操作走到占用工作区的一步时换上整页进度，离开这一步时撤下，如同步只在拉取那一步显示；
    /// 仓库换了、写操作已结束或进度类型没变时不改动。
    ///
    /// - Parameters:
    ///   - kind: 整页进度的结构化描述符；为 nil 时撤下。
    ///   - request: 发起写操作时的仓库代次。
    func showWorkspaceProgress(_ kind: WorkspaceProgressDescriptor?, request: Int) {
        guard engineHandle.showWorkspaceProgress(kind, requestGeneration: request) else {
            return
        }

        workspaceProgress = engineHandle.workspaceProgress.map {
            WorkspaceProgress(kind: $0.kind, detail: $0.detail)
        }
        bumpEngineRevision()
    }
}

// MARK: - Write Execution

extension RepositorySession {
    /// 写操作异常收尾：推送取消或失败状态，并在远端断线或真实失败时同步清理该仓库排队写入。
    private static func handleWriteFailure(
        _ error: any Error,
        descriptor: OperationDescriptor,
        write: RepositoryWrite,
        repository: RepositoryLocation,
        engine: SpookyEngine,
        continuation: AsyncStream<ActivityEvent>.Continuation
    ) -> Bool {
        let cancelled =
            Task.isCancelled || error is CancellationError
                || ((error as? GitError)?.isCancelled ?? false)

        continuation.yield(.status(cancelled ? .cancelled : .failed))

        // 失败的类别在 reportWriteFailure 归类后记录，这里只记取消
        if cancelled {
            Self.logger.info("写操作已取消：\(descriptor.logName, privacy: .public)")
        }

        // 遇到远端连接中断或未确认取消时，无论任务是否已取消或代次是否变化，均须立即清空该仓排队写入。
        if error is RemoteConnectionError {
            engine.writeQueue.disconnected(repository)
        } else if !cancelled {
            engine.writeQueue.failed(write)
        }

        return cancelled
    }

    /// 开始执行一个写操作：取消刷新、挂起各视图的读取，执行动作并记进 Activity；结束后刷新，再轮到队列里的下一项。
    ///
    /// - Parameters:
    ///   - operation: 写操作的动作与执行选项。
    ///   - write: 写操作在队列里的登记，已登记为执行中。
    func execute(_ operation: GitWriteOperation, as write: RepositoryWrite) {
        let repository = write.location
        let branch = status?.branch
        let request = generation

        suspendReadsForWriting()
        _ = engineHandle.beginWriting(requestGeneration: request, progress: operation.progress)
        isWriting = engineHandle.isWriting
        workspaceProgress = engineHandle.workspaceProgress.map {
            WorkspaceProgress(kind: $0.kind, detail: $0.detail)
        }
        bumpEngineRevision()
        let runner = makeRunner(repository)
        let finished = onWriteFinished
        let record = activityRecord(for: operation, write: write)
        let (events, continuation) = AsyncStream<ActivityEvent>.makeStream()
        let descriptor = operation.operation
        let success = operation.success
        let completion = operation.completion

        Self.logger.info("写操作开始：\(descriptor.logName, privacy: .public)")

        let reportFailure = failureReport(for: operation, branch: branch, in: repository) {
            continuation.yield($0)
        }

        // 已初始化子模块的指针被改动时随后更新或询问；按声明在操作前后记下仓库状态，供撤销与重做使用
        let checked = updatingSubmodules(after: operation.action, tracked: submodules.initialized)
        let recorded = recordingUndo(checked, operation: descriptor, target: operation.target, recording: operation.undo)
        let collector = collect(events, into: record, request: request)

        activeWrite = write
        writeTask = Task { [weak self, engine] in
            var succeeded = false

            // 状态与失败说明同样经流送出，落在最后一条记录上
            do {
                let context = WriteContext(send: { continuation.yield($0) })
                try await recorded(runner, context)

                continuation.yield(.status(Task.isCancelled ? .cancelled : .finished))
                Self.logger.info(
                    "写操作\(Task.isCancelled ? "已取消" : "完成", privacy: .public)：\(descriptor.logName, privacy: .public)"
                )

                if let self, generation == request, !Task.isCancelled {
                    succeeded = true
                    success?()
                }
            } catch {
                let cancelled = Self.handleWriteFailure(
                    error,
                    descriptor: descriptor,
                    write: write,
                    repository: repository,
                    engine: engine,
                    continuation: continuation
                )

                if let self, generation == request { reportFailure(error, cancelled) }
            }

            continuation.finish()
            await collector.value

            // 输出收完才结束记录，Remote 记录这时写进本机
            record?.finish()

            finished?(repository)
            self?.endWriting(request: request)
            engine.writeQueue.finish(write)
            completion?(succeeded)
        }

        let task = writeTask
        record?.cancel = { task?.cancel() }

        // 后台写操作给用户发起的写操作让路：说明经流写进当前的记录，停下后记为取消
        if operation.background {
            write.giveWay = { yieldingOperation in
                continuation.yield(.note(.autoFetchYielded(yieldingOperation), isError: true, trailingNewline: true))
                task?.cancel()
            }
        }
    }

    /// 写入前取消刷新与各视图的读取，旧结果不会在写入之后覆盖新状态。
    private func suspendReadsForWriting() {
        refreshTask?.cancel()
        refreshTask = nil

        contextTask?.cancel()
        contextTask = nil
        configurationTask?.cancel()
        configurationTask = nil
        svnReadTask?.cancel()
        svnReadTask = nil
        diffTask?.cancel()

        history.suspend()
        stashes.suspend()
        submodules.suspend()
        worktrees.suspend()
        nestedRepositories.suspend()

        engineHandle.suspendReadsForWriting()
        isRefreshing = false
        bumpEngineRevision()
    }

    /// 写操作结束：解除写入状态并完整刷新；期间关闭或换了仓库时不动。
    ///
    /// - Parameter request: 发起写操作时的仓库代次。
    private func endWriting(request: Int) {
        guard engineHandle.endWriting(requestGeneration: request) else {
            return
        }

        isWriting = false
        workspaceProgress = nil
        writeTask = nil
        activeWrite = nil
        bumpEngineRevision()

        refresh(full: true)
        offerSubmoduleUpdate()
    }

}

// MARK: - Private

extension RepositorySession {
    /// 把写操作的事件依次交给 Activity 记录；有整页进度时，Git 输出的最后一个非空行同时写进进度。
    ///
    /// - Parameters:
    ///   - events: 写操作的事件流。
    ///   - record: 写操作的 Activity 记录；不记 Activity 时为 nil。
    ///   - request: 发起写操作时的仓库代次，仓库换了之后不再改动进度。
    private func collect(
        _ events: AsyncStream<ActivityEvent>,
        into record: WriteActivity?,
        request: Int
    ) -> Task<Void, Never> {
        Task { [weak self] in
            for await event in events {
                record?.receive(event)

                // 没有整页进度时不写这个属性，免得观察它的界面随每块输出刷新
                if let self, generation == request, workspaceProgress != nil, let record {
                    let detail = record.current.rawLastLine

                    if engineHandle.updateWorkspaceProgressDetail(detail, requestGeneration: request) {
                        workspaceProgress?.detail = detail
                    }
                }
            }
        }
    }

    /// 记录刷新失败的日志类别。
    func logRefreshFailure(_ failure: CoreFailure) {
        Self.logger.error("刷新失败，类别 \(failure.kind.rawValue, privacy: .public)")
    }

    /// 写入失败时撤回临时勾选并报告错误，未合并分支的普通删除改为询问强制删除；服务器写入断线后结果未知，记下中断的写入等待重连核对。
    ///
    /// - Parameters:
    ///   - operation: 结构化操作描述符，用于断线后的核对报告。
    ///   - note: 补在恢复说明前面的结构化补充说明。
    ///   - branch: 写入前状态快照中的分支与 HEAD。
    func reportWriteFailure(
        _ error: Error,
        cancelled: Bool,
        operation: OperationDescriptor,
        note: FailureNoteDescriptor?,
        branch: BranchStatus?,
        in repository: RepositoryLocation
    ) {
        dropStagingOverrides()

        let remoteFailure = error as? RemoteConnectionError

        // 取消未确认仍须报告；普通取消只回到可刷新状态。
        if !cancelled || remoteFailure?.kind == .cancellationUnconfirmed {
            let failure = CoreFailure(
                error: error,
                opening: false,
                location: repository,
                writing: true,
                note: note
            )

            self.failure = failure
            Self.logger.error(
                "写操作失败：\(operation.logName, privacy: .public)，类别 \(failure.kind.rawValue, privacy: .public)"
            )

            // 未合并分支的普通删除改为询问是否强制删除，询问里带着失败的说明与 Git 原文；子模块的删除与添加同样改为询问
            if !offerForceDeletion(after: error), !offerSubmoduleRecovery(after: error) {
                onFailure?(failure)
            }
        }

        // 结果未知的服务器写入不重试，等待重连核对后再报告。
        if remoteFailure != nil {
            // 写入期间引用快照不刷新，此时读到的仍是写入前的远端跟踪分支
            let remotes = history.snapshot?.references.filter(\.isRemote) ?? []
            let interrupted = InterruptedWrite(
                operation: operation,
                branch: branch,
                time: Date(),
                remoteReferences: Dictionary(uniqueKeysWithValues: remotes.map { ($0.id, $0.objectID) })
            )

            engineHandle.recordInterruptedWrite(interrupted)
            interruptedWrite = engineHandle.interruptedWrite
            bumpEngineRevision()
            Self.logger.error("服务器写入在断线中中断，等待重连核对：\(operation.logName, privacy: .public)")
            reconnect()
        }
    }

    /// 不弹错误 sheet 的写入失败：结构化错误经 `send` 追加到 Activity 的记录；断线照常重连，结果由重连后的完整刷新核对。
    func recordQuietFailure(
        _ error: Error,
        cancelled: Bool,
        in repository: RepositoryLocation,
        send: (ActivityEvent) -> Void
    ) {
        dropStagingOverrides()

        guard !cancelled else {
            return
        }

        let failure = CoreFailure(error: error, opening: false, location: repository, writing: true)
        Self.logger.error("后台写操作失败，类别 \(failure.kind.rawValue, privacy: .public)")

        // Git 的原始输出已经流进日志，其余错误补上说明
        send(.note(
            .quietFailure(failure, includesDetails: !(error is GitError)),
            isError: true,
            leadingNewline: true,
            trailingNewline: true
        ))

        if error is RemoteConnectionError {
            reconnect()
        }
    }

    /// 重连成功后丢弃断线前的推断状态，报告中断写入的核对结果并完整刷新。
    func connectionRestored(_ remote: RemoteConnection, request: Int) async {
        let recovery = await remote.recovery
        let hasTrash = await remote.environment?.trash != nil

        guard generation == request else { return }

        guard
            let outcome = engineHandle.completeReconnectionRecovery(
                requestGeneration: request,
                recovery: recovery,
                serverHasTrash: hasTrash
            )
        else {
            return
        }

        withEngineSync {
            connectionState = .connected
            serverHasTrash = outcome.serverHasTrash
            self.recovery = outcome.recovery
            interruptedWrite = engineHandle.interruptedWrite
        }

        failure = nil
        dropStagingOverrides()
        bumpEngineRevision()

        // 之前没有挂载的目录在连上后可能已经挂上
        mounts.relocateUnmounted()

        // 只采用中断之后完成的核对；没有新的核对说明写入没有在服务器上开始。
        if let interruptedWrite = outcome.interruptedWrite {
            let checked = outcome.verifiedRecovery
            Self.logger.info(
                "中断的写入已核对：\(interruptedWrite.operation.logName, privacy: .public)，\(checked == nil ? "未在服务器上开始" : "取得中断后的核对结果", privacy: .public)"
            )
            onRecovery?(interruptedWrite, checked)
        }

        refresh(full: true)
    }

    /// 在屏蔽 `didSet` 反向写回的作用域内执行状态同步。
    func withEngineSync(_ body: () -> Void) {
        let wasSyncing = isSyncingFromEngine
        isSyncingFromEngine = true
        defer { isSyncingFromEngine = wasSyncing }
        body()
    }

    /// 清空连接恢复与中断写入的镜像状态。
    func resetRecoveryMirror() {
        recovery = nil
        interruptedWrite = nil
    }

    /// 绑定各子视图状态共享的持久化端口、Activity 列表与无头状态机回调。
    private func configureChildStates(handle: RepositoryEngineHandle) {
        // 各视图状态与会话共用同一持久化端口和 Activity 列表
        history.persistence = engine.persistence
        stashes.persistence = engine.persistence
        comparison.persistence = engine.persistence
        branchesReview.comparison.persistence = engine.persistence
        fileHistory.persistence = engine.persistence
        reflog.detail.persistence = engine.persistence

        history.activities = activities
        stashes.activities = activities
        submodules.activities = activities
        worktrees.activities = activities
        nestedRepositories.activities = activities
        fileHistory.activities = activities
        fileContent.activities = activities

        // Reflog 的详情不读引用，徽标、Refs 行与 HEAD 取本窗口历史的引用快照
        reflog.detail.referenceSource = history

        // 服务器仓库读完工作树清单后，查找仓库目录与新出现的工作树在这台 Mac 上的挂载
        worktrees.onLoad = { [weak self] in self?.locateMounts() }

        // 恢复的引用已不存在时，回到安全的 Working Copy 视图。
        history.onRestoreFailure = { [weak self] in
            self?.activeView = .workingCopy
            self?.onViewReset?()
        }

        // 回到历史时要找的提交排得很靠后时，由窗口询问是否继续加载
        history.onSlowLookup = { [weak self] in self?.onConfirm?($0) }

        // 历史引用快照变化时同步轻量的引用可用性摘要到无头引擎句柄
        history.onSnapshotChanged = { [weak self] snapshot in
            self?.syncReferenceSummary(snapshot)
        }

        // 将无头乐观暂存状态机变更同步至 `@Observable` 属性
        handle.staging.onChange = { [weak self] event in
            guard let self else { return }

            if case .changed(let phase, let overrides) = event {
                staging = phase
                stagingOverrides = overrides
            }
        }
    }
}
