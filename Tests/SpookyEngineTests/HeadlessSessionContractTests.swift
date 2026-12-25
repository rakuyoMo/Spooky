import Foundation
import SpookyCoreBindings
import SpookyDomain
import SpookyServices
import Synchronization
import Testing

// MARK: - HeadlessSessionContractTests

/// 验证 Stage 5 PR 6 迁入的无头仓库会话状态机、`HeadlessAutoFetchEngine`、`HeadlessMountStateEngine`
/// 与 `HeadlessShowInFinderFlow` 经 UniFFI 桥接至 Swift 的行为契约（零墙钟等待）。
@Suite("无头会话、自动获取与挂载桥接契约")
@MainActor
struct HeadlessSessionContractTests {
    /// 验证刷新代次隔离、进行中合并、跨快照选区延续与 `ServerLocalLocation` / `CommitMessage` 往返。
    @Test("刷新代次隔离、合并补刷、选区延续与领域 FFI 往返")
    func refreshGenerationSelectionAndDomainFFI() {
        let persistence = InMemoryPersistence()
        let engine = CoreEngine(persistence: persistence)
        defer { engine.close() }

        let repo = RepositoryLocation.remote(host: "srv", path: "/srv/session")
        let handle = engine.openRepositoryHandle()
        handle.open(repo)

        let gen1 = handle.generation

        guard case .started(let ticket1) = handle.beginRefresh(full: false, loadsDetails: true) else {
            Issue.record("预期首次刷新成功分配票据")
            return
        }

        #expect(handle.isRefreshing)
        #expect(!ticket1.effectiveFull)

        // 刷新进行中合并进 `full: true` 请求
        guard case .coalesced(let pendingFull) = handle.beginRefresh(full: true, loadsDetails: true) else {
            Issue.record("预期刷新进行中时合并后续请求")
            return
        }

        #expect(pendingFull)

        // 切仓后旧代次刷新快照应被拒绝
        let other = RepositoryLocation.local(path: "/tmp/other-session")
        handle.open(other)

        let staleStatus = WorkingCopyStatus(
            branch: BranchStatus(head: "main", oid: String(repeating: "a", count: 40)),
            entries: [StatusEntry(kind: .untracked, path: "draft.txt")]
        )
        #expect(
            handle.applyRefreshSnapshot(
                requestGeneration: gen1,
                refreshID: ticket1.refreshID,
                status: staleStatus
            ) == nil
        )
        #expect(handle.finishRefresh(requestGeneration: gen1, refreshID: ticket1.refreshID) == .ignored)

        // 新代次下未跟踪条目选中后经暂存变为已跟踪条目，选区按同路径延续
        let gen2 = handle.generation

        guard case .started(let ticket2) = handle.beginRefresh(full: true, loadsDetails: true) else {
            Issue.record("预期新代次刷新开始")
            return
        }

        let untrackedID = StatusRowIDBridge.make(path: "draft.txt", kind: .untracked)
        let trackedEntry = StatusEntry(kind: .tracked, path: "draft.txt", staged: .added)
        let initialStatus = WorkingCopyStatus(
            branch: BranchStatus(head: "main", oid: String(repeating: "b", count: 40)),
            entries: [StatusEntry(kind: .untracked, path: "draft.txt")]
        )
        _ = handle.applyRefreshSnapshot(
            requestGeneration: gen2,
            refreshID: ticket2.refreshID,
            status: initialStatus
        )
        _ = handle.finishRefresh(requestGeneration: gen2, refreshID: ticket2.refreshID)

        handle.selectEntry(selectedID: untrackedID, selectedIDs: [untrackedID], selectedEntry: nil)

        guard case .started(let ticket3) = handle.beginRefresh(full: true, loadsDetails: true) else {
            Issue.record("预期第三次刷新开始")
            return
        }

        let nextStatus = WorkingCopyStatus(
            branch: BranchStatus(head: "main", oid: String(repeating: "b", count: 40)),
            entries: [trackedEntry]
        )
        let applied3 = handle.applyRefreshSnapshot(
            requestGeneration: gen2,
            refreshID: ticket3.refreshID,
            status: nextStatus
        )
        #expect(applied3?.selectionChanged ?? false)
        #expect(applied3?.selectedID == StatusRowIDBridge.make(path: "draft.txt", kind: .tracked))
        #expect(applied3?.diffSide == .staged)

        // 验证 CommitMessage 与 ServerLocalLocation 的 Rust FFI 往返
        let formatted = CommitMessage.text(subject: "feat: 接入无头会话", body: "# comment\n正文")
        #expect(CommitMessage.hasComments(formatted, prefix: "#"))
        #expect(CommitMessage.removingComments(formatted, prefix: "#") == "feat: 接入无头会话\n\n正文\n")
        #expect(CommitMessage.parts(of: formatted) == ("feat: 接入无头会话", "# comment\n正文"))

        let folder = URL(filePath: "/Volumes/srv/session")
        persistence.set([repo.displayPath: folder.path], forKey: ServerLocalLocation.legacyKey)
        #expect(ServerLocalLocation.stored(for: repo, persistence: persistence) == .chosenFolder(folder))
        #expect(ServerLocalLocation.Method.smbMount.mounting == .smb)
        #expect(ServerLocalLocation.Method.chosenFolder.mounting == nil)
    }

    /// 验证轮询退避计算、断线中断写操作后重连核对解锁门槛与核对时间过滤。
    @Test("轮询退避与断线重连恢复解锁门槛")
    func pollingBackoffAndReconnectionRecoveryGate() {
        let engine = CoreEngine()
        defer { engine.close() }

        // 样本不足 3 次返回 base；满 3 次按最短耗时 × 5 拉长
        let base = Duration.seconds(2)
        #expect(RepositoryEngineHandle.pollInterval(base: base, recentReads: [.seconds(1), .seconds(2)]) == base)
        #expect(
            RepositoryEngineHandle.pollInterval(
                base: base,
                recentReads: [.seconds(1), .seconds(3), .seconds(2)]
            ) == .seconds(5)
        )

        let repo = RepositoryLocation.remote(host: "srv", path: "/srv/recovery")
        let handle = engine.openRepositoryHandle()
        handle.open(repo)
        handle.updateConnectionState(.connected)
        #expect(handle.canWrite)

        let active = handle.setActive(false)
        #expect(active.restartPolling)
        #expect(!active.triggerFullRefresh)
        #expect(handle.pollingState.baseInterval == .seconds(10))

        // 记录中断写操作后进入 awaiting_recovery 门槛：即便底层连接恢复为 Connected 仍禁止写入
        let t1 = Date(timeIntervalSince1970: 1_700_000_100)
        let interrupted = InterruptedWrite(
            operation: .sync(.push),
            branch: BranchStatus(head: "main", oid: String(repeating: "c", count: 40)),
            time: t1,
            remoteReferences: ["refs/remotes/origin/main": String(repeating: "c", count: 40)]
        )
        handle.recordInterruptedWrite(interrupted)
        #expect(handle.isAwaitingRecovery)
        #expect(!handle.canWrite)

        // 若重连核对时间戳早于中断时刻，verifiedRecovery 应为 nil，同时解除锁定
        let staleRecovery = RemoteRecoverySnapshot(
            status: WorkingCopyStatus(
                branch: BranchStatus(head: "main", oid: String(repeating: "c", count: 40)),
                entries: []
            ),
            indexLocked: false,
            merging: false,
            rebasing: false,
            checkedAt: t1.addingTimeInterval(-10)
        )
        let outcome = handle.completeReconnectionRecovery(
            requestGeneration: handle.generation,
            recovery: staleRecovery,
            serverHasTrash: true
        )

        #expect(outcome?.interruptedWrite == interrupted)
        #expect(outcome?.verifiedRecovery == nil)
        #expect(outcome?.serverHasTrash ?? false)
        #expect(!handle.isAwaitingRecovery)
        #expect(handle.serverHasTrash)
        #expect(handle.canWrite)
    }

    /// 验证三模式提交草稿、修补恢复、`finalizePendingCommitReset`、注释提示计划与 `can…` 可用性矩阵。
    @Test("三模式草稿、注释计划与操作可用性矩阵")
    func commitDraftsAndAvailabilityMatrix() {
        let persistence = InMemoryPersistence()
        let engine = CoreEngine(persistence: persistence)
        defer { engine.close() }

        let repo = RepositoryLocation.local(path: "/tmp/commit-avail")
        let handle = engine.openRepositoryHandle()
        handle.open(repo)

        let headOid = String(repeating: "1", count: 40)

        guard case .started(let ticket) = handle.beginRefresh(full: true, loadsDetails: true) else {
            Issue.record("预期刷新票据")
            return
        }

        let status = WorkingCopyStatus(
            branch: BranchStatus(head: "main", oid: headOid),
            entries: [StatusEntry(kind: .tracked, path: "a.swift", staged: .modified)]
        )
        _ = handle.applyRefreshSnapshot(requestGeneration: handle.generation, refreshID: ticket.refreshID, status: status)
        _ = handle.finishRefresh(requestGeneration: handle.generation, refreshID: ticket.refreshID)

        // 注入含最近提交的上下文，测试修补切换保留与恢复普通草稿
        let ctx = FfiWorkingCopyContext(
            lastMessage: "上次提交\n\n上次正文",
            operation: nil,
            progress: nil,
            preparedMessage: ""
        )
        _ = handle.applyContext(requestGeneration: handle.generation, coveredResolved: [], context: ctx)

        handle.setCommitMessage(subject: "新标题", body: "新正文")
        #expect(handle.canCommit)
        #expect(handle.canAmend)
        #expect(handle.setAmend(true))
        #expect(handle.commitState.commitSubject == "上次提交")
        #expect(handle.commitState.originalDraft == HeadlessCommitDraft(subject: "新标题", body: "新正文"))

        // 提交成功进入延迟重置窗口，关闭前立即结算恢复普通草稿
        let restoring = handle.amendRestorationDraft()
        handle.beginSuccessfulCommitReset(restoringDraft: restoring)
        #expect(!handle.canCommit)
        #expect(handle.finalizePendingCommitReset())
        #expect(handle.commitState.commitSubject == "新标题")
        #expect(!handle.commitState.amend)

        // 注释计划检查
        let plan = handle.prepareCommitMessagePlan(
            message: "# only comment",
            warnsComments: false,
            stripsComments: true
        )
        #expect(plan == .needsPrompt(stripped: "", original: "# only comment", strippedIsEmpty: true))

        // 引用摘要与操作可用性矩阵
        handle.syncReferenceSummary(
            requestGeneration: handle.generation,
            remoteNames: [],
            remoteURLs: [],
            localBranchIDs: ["refs/heads/main"],
            remoteBranchIDs: []
        )
        #expect(handle.pushPublishesRepository)
        #expect(!handle.canFetch)
        #expect(!handle.canPublishRepository(hasAccountsOverride: false))
        #expect(handle.canPushHead(hasAccountsOverride: true))

        // 同步带远端快照并校验 O(1) 条目标记可用性
        handle.syncReferenceSummary(
            requestGeneration: handle.generation,
            remoteNames: ["origin"],
            remoteURLs: ["https://github.com/octocat/spooky.git"],
            localBranchIDs: ["refs/heads/main"],
            remoteBranchIDs: ["refs/remotes/origin/main"]
        )
        #expect(handle.canFetch)
        #expect(handle.canPull)
        #expect(handle.canPush)
        #expect(handle.canStageFlags(HeadlessEntryAvailabilityFlags(hasUnstaged: true)))
        #expect(!handle.canResolveFlags(HeadlessEntryAvailabilityFlags(hasConflicted: false)))
    }
}

// MARK: - AutoFetch, Mount & ShowInFinder Contract Tests

extension HeadlessSessionContractTests {
    /// 验证 `HeadlessAutoFetchEngine` 的进入等待、周期检查、配置变更与步进复核。
    @Test("无头自动获取调度、配置重排与步进校验")
    func headlessAutoFetchLifecycle() {
        let persistence = InMemoryPersistence()
        let engine = CoreEngine(persistence: persistence)
        defer { engine.close() }

        let settings = EngineSettingsStore(persistence: persistence)
        let now = Date(timeIntervalSince1970: 1_700_000_000)
        let clockState = Mutex(now)
        let handle = engine.openRepositoryHandle()
        let repo = RepositoryLocation.remote(host: "srv", path: "/srv/autofetch")
        handle.open(repo)

        let autoFetch = HeadlessAutoFetchEngine(
            handle: handle,
            settings: settings,
            clock: { clockState.withLock { $0 } }
        )
        autoFetch.start()
        #expect(autoFetch.isStarted)
        #expect(autoFetch.nextCheck == now.addingTimeInterval(HeadlessAutoFetchEngine.initialDelay))

        // 进入仓库时快照与连接均未就绪：进入等待态并保留待执行标记
        autoFetch.entered()
        #expect(autoFetch.isPendingEnterFetch)
        #expect(autoFetch.prepareCheck(at: now, showsRepository: true, isNetworkAvailable: true) == .deferredUntilReady)

        // 连接就绪并同步远端快照后产出候选名单
        handle.updateConnectionState(.connected)
        handle.syncReferenceSummary(
            requestGeneration: handle.generation,
            remoteNames: ["origin"],
            remoteURLs: [],
            localBranchIDs: ["refs/heads/main"],
            remoteBranchIDs: []
        )

        let plan = autoFetch.prepareCheck(at: now, showsRepository: true, isNetworkAvailable: true)
        #expect(plan == .candidates(repository: repo, dueRemotes: ["origin"], requiresHost: false, entering: true))
        #expect(autoFetch.canContinueStep(expectedRepository: repo, entering: true, showsRepository: true))
        #expect(!autoFetch.canContinueStep(expectedRepository: repo, entering: true, showsRepository: false))

        clockState.withLock { $0 = now.addingTimeInterval(5) }
        autoFetch.pause()
        #expect(autoFetch.nextCheck == nil)
        autoFetch.stop()
        #expect(!autoFetch.isStarted)
    }

    /// 验证 `HeadlessMountStateEngine` 与 `HeadlessShowInFinderFlow` 完整流转与取消隔离。
    @Test("无头挂载状态机与 Show in Finder 4 步流转")
    func headlessMountAndShowInFinderFlow() {
        let persistence = InMemoryPersistence()
        let mounts = HeadlessMountStateEngine()
        let repo = RepositoryLocation.remote(host: "srv", path: "/srv/repo")

        _ = mounts.load(.smbMount(share: nil), for: repo, mountsInBackground: true)
        #expect(mounts.backgroundMountPending)
        #expect(mounts.takeBackgroundMountPlan()?.repository == repo)
        #expect(!mounts.backgroundMountPending)

        let locatePlans = mounts.planLocate(paths: [repo.path], refreshes: false)
        #expect(locatePlans.count == 1)
        #expect(mounts.status == .searching)

        // 模拟未挂载，由 Show in Finder 触发挂载并失败切入表单
        #expect(mounts.completeLocate(path: repo.path, token: locatePlans[0].token, foundLocalPath: nil))
        #expect(mounts.status == .notMounted)

        let flow = HeadlessShowInFinderFlow(mounts: mounts, host: "srv", paths: [repo.path], isConnected: false)
        #expect(flow.step == .connecting)
        #expect(flow.onConnected() == .search)

        let mountPlans = mounts.planLocate(paths: [repo.path], refreshes: true)
        _ = mounts.completeLocate(path: repo.path, token: mountPlans[0].token, foundLocalPath: nil)
        #expect(flow.onSearchFinished(abbreviatedFolder: nil) == .mount)

        let ticket = mounts.beginMount()
        #expect(ticket != nil)

        if let ticket {
            let fail = HeadlessLocalLocationFailureRecord(reasonKind: .notInShare, output: nil)
            _ = mounts.finishMount(ticket: ticket, result: .failure(fail), persistence: persistence)
            #expect(flow.onMountFinished() == .showForm(reason: nil, failure: fail))
        }

        // 切回自动查找并记录已挂载卷后解析本机 URL
        _ = mounts.save(.automatic, persistence: persistence)
        mounts.recordFound(remotePath: repo.path, localPath: "/Volumes/srv/repo")
        #expect(flow.resolveSavedPaths() == [URL(filePath: "/Volumes/srv/repo")])

        flow.cancel()
        #expect(flow.isCancelled)
        #expect(flow.markClosed())
        #expect(!flow.markClosed())
    }

    /// 验证 `WorkingCopyStatus.rawPorcelainV2` 判等忽略语义、porcelain 快路径与轻量草稿快照。
    @Test("Porcelain 快路径、WorkingCopyStatus 判等与轻量草稿同步")
    func porcelainFastPathAndDraftSnapshot() throws {
        let oid = String(repeating: "d", count: 40)
        let raw = Data("# branch.oid \(oid)\0# branch.head main\0? a.txt\0".utf8)
        let parsed = try WorkingCopyStatus(porcelainV2: raw)
        let manual = WorkingCopyStatus(
            branch: BranchStatus(head: "main", oid: oid),
            entries: [StatusEntry(kind: .untracked, path: "a.txt")]
        )

        #expect(parsed == manual)
        #expect(parsed.rawPorcelainV2 == raw)
        #expect(manual.rawPorcelainV2 == nil)

        let engine = CoreEngine()
        defer { engine.close() }

        let handle = engine.openRepositoryHandle()
        handle.open(.local(path: "/tmp/porcelain-fast-path"))

        guard case .started(let ticket) = handle.beginRefresh(full: true, loadsDetails: true) else {
            Issue.record("预期发起刷新成功")
            return
        }

        let outcome = handle.applyRefreshSnapshot(
            requestGeneration: handle.generation,
            refreshID: ticket.refreshID,
            status: parsed
        )
        #expect(outcome?.statusChanged ?? false)
        #expect(handle.workingCopySummary.entryCount == 1)
        _ = handle.finishRefresh(requestGeneration: handle.generation, refreshID: ticket.refreshID)

        handle.setCommitMessage(subject: "feat: draft", body: "details")
        let attemptID = handle.beginCommitting()
        #expect(handle.commitAttemptID == attemptID)

        let draft = handle.commitDraftState
        #expect(draft.commitSubject == "feat: draft")
        #expect(draft.commitBody == "details")
        #expect(draft.isCommitting)
        #expect(!draft.showsCommitProgress)
    }
}

// MARK: - StatusRowIDBridge

/// 测试辅助构造 ``StatusRowID``，保持文件可读。
private enum StatusRowIDBridge {
    /// 构造工作区行稳定标识。
    static func make(path: String, kind: StatusEntry.Kind) -> StatusRowID {
        StatusRowID(path: path, kind: kind)
    }
}
