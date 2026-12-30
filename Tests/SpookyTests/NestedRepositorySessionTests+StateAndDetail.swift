import AppKit
import Foundation
import SpookyDomain
import SpookyServices
import SwiftUI
import Synchronization
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - State, Interaction & Detail Contracts

extension NestedRepositorySessionTests {
    /// 首轮嵌套仓库扫描在途期间到达的刷新请求必须合入单槽位并在首轮结束后衔接补跑，
    /// 合并记账与交互标记；`suspend()` 与 `close()` 必须同步清空待补跑槽位。
    @Test("嵌套仓库在途刷新合并待补跑且尊重挂起与关闭")
    func pendingRefreshQueuesDuringInFlightScanAndHonorsSuspendAndClose() async throws {
        let root = try FileViewsTests.temporaryDirectory().resolvingSymlinksInPath()
        defer { try? FileManager.default.removeItem(at: root) }

        let tools = root.appending(path: "tools", directoryHint: .isDirectory)
        let repository = root.appending(path: "host-repo", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: tools, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: repository, withIntermediateDirectories: true)

        let location = RepositoryLocation.local(path: repository.path)
        let baseRunner = try await Self.initializeHostRepository(at: repository)
        try await Self.createCommittedNestedRepo(at: repository.appending(path: "alpha"))

        let gate = try ProcessGate(in: tools, name: "nested-pending")
        let gatedRunner = try Self.metadataGatedRunner(location: location, tools: tools, gate: gate)
        let state = RepositoryNestedRepositoryState()

        // 首轮扫描推进到阶段 3 单仓元数据查询后停在闸门上，此时目录快照已固定为仅有 `alpha`
        try gate.arm()
        state.refresh(runner: gatedRunner, records: false)
        await gate.arrival()

        // 在途期间新增 `beta`，先以 `records: false`、再以 `records: true` 触发刷新
        try await Self.createCommittedNestedRepo(at: repository.appending(path: "beta"))
        state.refresh(runner: baseRunner.allowingInteraction(false), records: false)
        state.refresh(runner: baseRunner, records: true)

        gate.release()
        await state.waitForRefresh()

        #expect(state.items.map(\.relativePath) == ["alpha", "beta"])
        #expect(
            state.activities.items.contains {
                $0.operation == .read(.nestedRepositories) && $0.repository == location
            }
        )

        // 挂起必须取消在途扫描并清空待补跑槽位，不得在放行后覆盖既有快照
        try gate.arm()
        state.refresh(runner: gatedRunner, records: false)
        await gate.arrival()

        try FileManager.default.removeItem(at: repository.appending(path: "beta"))
        state.refresh(runner: baseRunner, records: false)
        state.suspend()
        gate.release()

        #expect(state.activeTasks.isEmpty)
        #expect(state.items.map(\.relativePath) == ["alpha", "beta"])

        // 关闭同样必须清空待补跑槽位并重置全部状态
        try gate.arm()
        state.refresh(runner: gatedRunner, records: false)
        await gate.arrival()

        state.refresh(runner: baseRunner, records: false)
        state.close()
        gate.release()

        #expect(state.activeTasks.isEmpty)
        #expect(state.items.isEmpty)
        #expect(!state.isLoaded)
    }

    /// 底层无头引擎绕过 `state.suspend()` 直接推进代次后，旧代次入队的待补跑槽位必须被清理，
    /// 无论旧任务先收尾再发起新刷新，还是旧任务收尾前新刷新已直启，均不得触发跨代次幽灵补跑。
    @Test("底层引擎推进代次后旧代次待补跑不得跨代次覆盖新清单")
    func pendingRefreshDoesNotLeakAcrossUnderlyingGenerationAdvances() async throws {
        let root = try FileViewsTests.temporaryDirectory().resolvingSymlinksInPath()
        defer { try? FileManager.default.removeItem(at: root) }

        let tools = root.appending(path: "tools", directoryHint: .isDirectory)
        let staleRepository = root.appending(path: "stale-host", directoryHint: .isDirectory)
        let freshRepository = root.appending(path: "fresh-host", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: tools, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: staleRepository, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: freshRepository, withIntermediateDirectories: true)

        let staleLocation = RepositoryLocation.local(path: staleRepository.path)

        _ = try await Self.initializeHostRepository(at: staleRepository)
        try await Self.createCommittedNestedRepo(at: staleRepository.appending(path: "stale-only"))

        let freshRunner = try await Self.initializeHostRepository(at: freshRepository)
        try await Self.createCommittedNestedRepo(at: freshRepository.appending(path: "fresh-only"))

        let staleCounterFile = tools.appending(path: "stale-pending-count.log")
        let stalePendingRunner = try Self.countingRunner(
            location: staleLocation,
            tools: tools,
            counterFile: staleCounterFile,
            scriptName: "stale-pending-git"
        )

        let staleInvocationCount: () -> Int = {
            guard
                let data = try? Data(contentsOf: staleCounterFile),
                let text = String(data: data, encoding: .utf8)
            else {
                return 0
            }

            return text.split(separator: "\n").count
        }

        let engine = CoreEngine(persistence: InMemoryPersistence())
        defer { engine.close() }

        let handle = engine.openRepositoryHandle()
        handle.open(staleLocation)
        let state = RepositoryNestedRepositoryState(core: handle.nestedRepositories)

        // 时序 1：在途刷新 A 期间入队旧代次待补跑 → 经句柄挂起推进代次 → 先放行 A 收尾再启动新代次刷新 C
        let firstGate = try ProcessGate(in: tools, name: "nested-stale-finish-first")
        let firstGatedRunner = try Self.metadataGatedRunner(
            location: staleLocation,
            tools: tools,
            gate: firstGate,
            scriptName: "gated-git-first"
        )

        try firstGate.arm()
        state.refresh(runner: firstGatedRunner, records: false)
        await firstGate.arrival()

        let firstTask = try #require(state.activeTasks.first)
        state.refresh(runner: stalePendingRunner, records: false)

        // 绕过 state.suspend() 直接由共享句柄推进代次并释放单飞占位
        handle.suspendReadsForWriting()
        firstGate.release()
        await firstTask.value

        state.refresh(runner: freshRunner, records: false)
        await state.waitForRefresh()

        #expect(state.items.map(\.relativePath) == ["fresh-only"])
        #expect(staleInvocationCount() == 0)

        // 时序 2：在途刷新 A 期间入队旧代次待补跑 → 直接挂起底层核心推进代次 → A 收尾前立即直启新代次刷新 C
        let secondGate = try ProcessGate(in: tools, name: "nested-stale-start-before-finish")
        let secondGatedRunner = try Self.metadataGatedRunner(
            location: staleLocation,
            tools: tools,
            gate: secondGate,
            scriptName: "gated-git-second"
        )

        try secondGate.arm()
        state.refresh(runner: secondGatedRunner, records: false)
        await secondGate.arrival()

        let secondTask = try #require(state.activeTasks.first)
        state.refresh(runner: stalePendingRunner, records: false)

        // 同一次主线程同步区间内推进底层代次并直启新刷新，确保新任务在旧任务收尾前接管槽位
        state.core.suspend()
        state.refresh(runner: freshRunner, records: false)

        #expect(secondTask.isCancelled)

        secondGate.release()
        await secondTask.value
        await state.waitForRefresh()

        #expect(state.items.map(\.relativePath) == ["fresh-only"])
        #expect(staleInvocationCount() == 0)
    }

    /// 刷新任务在未调用 `suspend()` 时独立被取消后，必须释放 `task` 句柄且不得误标首次加载完成。
    @Test("未挂起取消刷新必须清理任务句柄且不阻塞等待")
    func cancelledRefreshWithoutSuspendCleansTaskHandleWithoutBlockingWait() async throws {
        let root = try FileViewsTests.temporaryDirectory().resolvingSymlinksInPath()
        defer { try? FileManager.default.removeItem(at: root) }

        let tools = root.appending(path: "tools", directoryHint: .isDirectory)
        let repository = root.appending(path: "host-repo", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: tools, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: repository, withIntermediateDirectories: true)

        let location = RepositoryLocation.local(path: repository.path)
        let normalRunner = try await Self.initializeHostRepository(at: repository)
        try await Self.createCommittedNestedRepo(at: repository.appending(path: "alpha"))

        let gate = try ProcessGate(in: tools, name: "nested-cancel")
        let gatedRunner = try Self.metadataGatedRunner(location: location, tools: tools, gate: gate)
        let state = RepositoryNestedRepositoryState()

        try gate.arm()
        state.refresh(runner: gatedRunner, records: false)
        await gate.arrival()

        let activeTask = try #require(state.activeTasks.first)
        activeTask.cancel()
        gate.release()

        await activeTask.value

        #expect(state.activeTasks.isEmpty)
        #expect(!state.isLoaded)

        // 句柄已清理后 `waitForRefresh()` 必须立即返回，且后续仍可正常发起新刷新
        await state.waitForRefresh()

        state.refresh(runner: normalRunner, records: false)
        await state.waitForRefresh()
        #expect(state.isLoaded)
        #expect(state.items.map(\.relativePath) == ["alpha"])
    }

    /// 会话 `loadDetails` 自动刷新触发嵌套仓库扫描时，必须禁用交互式 Git 与 SSH 回调。
    @Test("自动刷新嵌套仓库禁用交互式凭据回调")
    func automaticLoadDetailsDisablesInteractionForNestedRepositories() async throws {
        let root = try FileViewsTests.temporaryDirectory().resolvingSymlinksInPath()
        defer { try? FileManager.default.removeItem(at: root) }

        // macOS Unix domain socket 路径上限为 104 字节，将隔离 HOME 放在 `/tmp` 短路径下确保中继 socket 正常建立
        let shortHome = URL(
            filePath: "/tmp/sp-nh-\(UUID().uuidString.prefix(8))",
            directoryHint: .isDirectory
        )
        let tools = root.appending(path: "tools", directoryHint: .isDirectory)
        let repository = root.appending(path: "host-repo", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: shortHome, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: shortHome) }
        try FileManager.default.createDirectory(at: tools, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: repository, withIntermediateDirectories: true)

        _ = try await Self.initializeHostRepository(at: repository)
        try await Self.createCommittedNestedRepo(at: repository.appending(path: "subrepo"))

        let remote = try Self.makeInteractionProbeRemote(
            tools: tools,
            repository: repository,
            shortHome: shortHome
        )

        let recordedInteractions = Mutex<[Bool]>([])
        await remote.setCallbackHandler { request in
            recordedInteractions.withLock { $0.append(request.isInteractive) }
            return nil
        }

        let opened = try await remote.open()

        let location = opened.location
        let session = RepositorySession(
            makeRunner: { _ in GitRunner(location: location, remote: remote) },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        session.display(location)

        session.loadDetails(
            of: WorkingCopyStatus(branch: BranchStatus(), entries: []),
            in: location,
            full: true,
            records: false,
            statusChanged: true,
            contentChanged: false
        )
        await session.nestedRepositories.waitForRefresh()

        #expect(session.nestedRepositories.failure == nil)
        #expect(session.nestedRepositories.items.map(\.relativePath) == ["subrepo"])
        #expect(recordedInteractions.withLock { $0 } == [false])

        // 详情页失败重试等用户主动刷新入口保持交互式回调权限并记入 Activity
        session.refreshNestedRepositories()
        await session.nestedRepositories.waitForRefresh()

        #expect(recordedInteractions.withLock { $0 } == [false, true])

        session.close()
        await remote.close()
    }

    /// `RepositorySession.waitForRefresh()` 只等待写前可用性依赖的主状态、身份、引用与工作树刷新，
    /// 不得等待纯只读嵌套仓库全盘扫描，避免反向阻塞写队列。
    @Test("会话 waitForRefresh 不受在途嵌套仓库扫描阻塞")
    func sessionWaitForRefreshDoesNotBlockOnNestedRepositoryScan() async throws {
        let root = try FileViewsTests.temporaryDirectory().resolvingSymlinksInPath()
        defer { try? FileManager.default.removeItem(at: root) }

        let tools = root.appending(path: "tools", directoryHint: .isDirectory)
        let repository = root.appending(path: "host-repo", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: tools, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: repository, withIntermediateDirectories: true)

        let location = RepositoryLocation.local(path: repository.path)
        _ = try await Self.initializeHostRepository(at: repository)
        try await Self.createCommittedNestedRepo(at: repository.appending(path: "alpha"))

        let gate = try ProcessGate(in: tools, name: "nested-nonblocking-wait")
        let gatedRunner = try Self.metadataGatedRunner(
            location: location,
            tools: tools,
            gate: gate,
            scriptName: "gated-git-session-wait",
            pathPattern: "alpha"
        )

        let session = RepositorySession(
            makeRunner: { _ in gatedRunner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        var gateReleased = false
        defer {
            if !gateReleased {
                gate.release()
            }

            session.close()
        }

        session.display(location)

        try gate.arm()
        session.refresh(full: true)
        await gate.arrival()

        // 等主状态、身份上下文、引用与工作树刷新全部结束，仅保留嵌套仓库扫描停在闸门上
        while let task = session.refreshTask ?? session.contextTask ?? session.history.referenceTask {
            await task.value
        }

        await session.worktrees.waitForRefresh()
        #expect(session.status != nil)
        #expect(!session.isRefreshing)
        #expect(!session.nestedRepositories.activeTasks.isEmpty)

        // 嵌套仓库仍停在闸门上时启动 `session.waitForRefresh()`，验证主队列让出后即可完成
        var waitFinished = false
        let waitTask = Task {
            await session.waitForRefresh()
            waitFinished = true
        }

        for _ in 0 ..< 16 {
            if waitFinished {
                break
            }

            await Task.yield()
        }

        #expect(waitFinished)
        #expect(!session.nestedRepositories.activeTasks.isEmpty)

        // 先放行闸门再回收等待任务，确保无论断言结果如何都不会挂起测试
        gate.release()
        gateReleased = true
        await waitTask.value
        await session.nestedRepositories.waitForRefresh()

        #expect(session.nestedRepositories.items.map(\.relativePath) == ["alpha"])
    }

    /// 嵌套仓库首次扫描失败时展示整页错误详情而非缺失空状态；首次加载成功后若后续刷新失败，
    /// 详情页保留旧快照表格并在下方同步展示错误详情与重试入口，重试成功后自动消失。
    @Test("嵌套仓库扫描失败时详情页展示错误详情并保留旧快照")
    func detailViewShowsFailureStateInsteadOfMissingWhenLoadFails() async throws {
        let root = try FileViewsTests.temporaryDirectory().resolvingSymlinksInPath()
        defer { try? FileManager.default.removeItem(at: root) }

        let tools = root.appending(path: "tools", directoryHint: .isDirectory)
        let repository = root.appending(path: "host-repo", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: tools, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: repository, withIntermediateDirectories: true)

        let location = RepositoryLocation.local(path: repository.path)
        let workingRunner = try await Self.initializeHostRepository(at: repository)
        try await Self.createCommittedNestedRepo(at: repository.appending(path: "packages/tool"))

        let failingGit = try Self.writeExecutableScript(
            at: tools.appending(path: "failing-git"),
            body: """
                #!/bin/sh
                echo "fatal: simulated scan failure" >&2
                exit 128
                """
        )

        let failingRunner = GitRunner(
            location: location,
            executablePath: failingGit.path,
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
            ])
        )

        let shouldFail = Mutex(true)
        let session = RepositorySession(
            makeRunner: { _ in shouldFail.withLock { $0 } ? failingRunner : workingRunner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        defer { session.close() }

        session.display(location)
        session.showNestedRepository("packages/tool")
        session.nestedRepositories.refresh(runner: failingRunner, records: false)
        await session.nestedRepositories.waitForRefresh()

        let failure = try #require(session.nestedRepositories.failure)
        #expect(session.nestedRepositories.isLoaded)
        #expect(session.nestedRepositories.selected == nil)

        let body = NestedRepositoryDetailView(session: session).body
        let emptyStates = Self.collectViews(ofType: EmptyStateView<EmptyView>.self, in: body)
        let failureViews = Self.collectViews(ofType: FailureDetailsView.self, in: body)
        let localizedFailure = FailureLocalizer.localize(failure)

        #expect(emptyStates.isEmpty)
        let failureView = try #require(failureViews.first)
        #expect(failureView.failure.title == localizedFailure.title)

        // 点击详情页重试按钮后触发手动刷新并恢复目标嵌套仓库详情
        let retry = try #require(failureView.retry)
        shouldFail.withLock { $0 = false }
        retry()
        await session.nestedRepositories.waitForRefresh()

        #expect(session.nestedRepositories.failure == nil)
        #expect(session.nestedRepositories.selected?.relativePath == "packages/tool")

        // 首次加载成功后若后续扫描失败，保留旧快照行并在下方同时展示错误详情与重试入口
        shouldFail.withLock { $0 = true }
        session.nestedRepositories.refresh(runner: failingRunner, records: false)
        await session.nestedRepositories.waitForRefresh()

        let refreshFailure = try #require(session.nestedRepositories.failure)
        #expect(session.nestedRepositories.selected?.relativePath == "packages/tool")

        let staleBody = NestedRepositoryDetailView(session: session).body
        let staleRows = Self.collectViews(ofType: RemoteSettingRow.self, in: staleBody)
        let staleFailureViews = Self.collectViews(ofType: FailureDetailsView.self, in: staleBody)

        #expect(!staleRows.isEmpty)
        #expect(!staleFailureViews.isEmpty)

        let staleFailureView = try #require(staleFailureViews.first)
        #expect(staleFailureView.failure.title == FailureLocalizer.localize(refreshFailure).title)

        // 通过下方错误卡片触发重试并在成功后清空错误卡片，同时保留详情表格
        let staleRetry = try #require(staleFailureView.retry)
        shouldFail.withLock { $0 = false }
        staleRetry()
        await session.nestedRepositories.waitForRefresh()

        #expect(session.nestedRepositories.failure == nil)
        #expect(session.nestedRepositories.selected?.relativePath == "packages/tool")

        let recoveredBody = NestedRepositoryDetailView(session: session).body
        #expect(!Self.collectViews(ofType: RemoteSettingRow.self, in: recoveredBody).isEmpty)
        #expect(Self.collectViews(ofType: FailureDetailsView.self, in: recoveredBody).isEmpty)
    }

    /// 嵌套仓库详情页在版本与分支均不可读时必须显示不可用，仅在有提交且无分支引用时显示分离 HEAD。
    @Test("嵌套仓库详情页区分不可读分支、分离 HEAD 与未出生分支")
    func detailViewShowsNotAvailableForUnreadableBranchAndDetachedForDetachedHead() async throws {
        let root = try FileViewsTests.temporaryDirectory().resolvingSymlinksInPath()
        defer { try? FileManager.default.removeItem(at: root) }

        let repository = root.appending(path: "host-repo", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: repository, withIntermediateDirectories: true)

        let location = RepositoryLocation.local(path: repository.path)
        let runner = try await Self.initializeHostRepository(at: repository)

        // 1. 损坏 `gitdir:` 指向不存在路径：版本与分支均不可读
        let unreadableDir = repository.appending(path: "unreadable-gitdir", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: unreadableDir, withIntermediateDirectories: true)
        try Data("gitdir: /nonexistent/spooky-missing-gitdir\n".utf8)
            .write(to: unreadableDir.appending(path: ".git"))

        // 2. 已提交并切到分离 HEAD：`head != nil` 且 `branch == nil`
        let detachedDir = repository.appending(path: "detached-repo", directoryHint: .isDirectory)
        let detachedRunner = try await Self.createCommittedNestedRepo(at: detachedDir)
        _ = try await detachedRunner.run(["checkout", "--detach", "-q", "HEAD"])

        // 3. 未出生分支：`head == nil` 且 `branch == "refs/heads/main"`
        let unbornDir = repository.appending(path: "unborn-repo", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: unbornDir, withIntermediateDirectories: true)
        _ = try await FileViewsTests.initializeRepository(at: .local(path: unbornDir.path))

        let session = RepositorySession(
            makeRunner: { _ in runner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        defer { session.close() }

        session.display(location)
        session.nestedRepositories.refresh(runner: runner, records: false)
        await session.nestedRepositories.waitForRefresh()

        let revisionLabel = AppLocalization.text("nestedRepository.field.revision")
        let branchLabel = AppLocalization.text("nestedRepository.field.branch")
        let notAvailable = AppLocalization.text("submodule.notAvailable")
        let detachedShort = AppLocalization.text("branch.detachedShort")

        // 不可读仓库不得被误标为分离 HEAD
        session.showNestedRepository("unreadable-gitdir")
        let unreadableItem = try #require(session.nestedRepositories.selected)
        #expect(unreadableItem.head == nil)
        #expect(unreadableItem.branch == nil)
        #expect(NestedRepositoryDetailView.branchDisplayValue(for: unreadableItem) == notAvailable)

        let unreadableRows = Self.settingRows(of: session)
        let unreadableBranchRow = try #require(unreadableRows[branchLabel])
        #expect(unreadableRows[revisionLabel]?.value == notAvailable)
        #expect(unreadableBranchRow.value == notAvailable)
        #expect(unreadableBranchRow.secondary)

        // 真正的分离 HEAD 继续显示分离 HEAD
        session.showNestedRepository("detached-repo")
        let detachedItem = try #require(session.nestedRepositories.selected)
        #expect(NestedRepositoryDetailView.branchDisplayValue(for: detachedItem) == detachedShort)

        let detachedRows = Self.settingRows(of: session)
        let detachedBranchRow = try #require(detachedRows[branchLabel])
        #expect(detachedBranchRow.value == detachedShort)
        #expect(detachedBranchRow.secondary)

        // 未出生分支继续显示分支名 `main`，同时版本显示不可用
        session.showNestedRepository("unborn-repo")
        let unbornItem = try #require(session.nestedRepositories.selected)
        #expect(NestedRepositoryDetailView.branchDisplayValue(for: unbornItem) == "main")

        let unbornRows = Self.settingRows(of: session)
        let unbornBranchRow = try #require(unbornRows[branchLabel])
        #expect(unbornRows[revisionLabel]?.value == notAvailable)
        #expect(unbornBranchRow.value == "main")
        #expect(!unbornBranchRow.secondary)
    }
}

// MARK: - Private Helpers

extension NestedRepositorySessionTests {
    /// 初始化带单次提交的隔离宿主仓库并返回隔离执行器。
    private static func initializeHostRepository(at directory: URL) async throws -> GitRunner {
        let runner = try await FileViewsTests.initializeRepository(at: .local(path: directory.path))
        try Data("host\n".utf8).write(to: directory.appending(path: "README.md"))
        _ = try await runner.run(["add", "README.md"])
        _ = try await runner.run(["commit", "-q", "-m", "initial"])
        return runner
    }

    /// 在指定目录初始化带初始提交的嵌套仓库并返回其隔离执行器。
    @discardableResult
    private static func createCommittedNestedRepo(at directory: URL) async throws -> GitRunner {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)

        let runner = try await FileViewsTests.initializeRepository(at: .local(path: directory.path))
        try Data("seed\n".utf8).write(to: directory.appending(path: "README.md"))
        _ = try await runner.run(["add", "README.md"])
        _ = try await runner.run(["commit", "-q", "-m", "seed"])
        return runner
    }

    /// 构造仅在阶段 3 单仓元数据读取（`rev-parse --verify --quiet HEAD`）上停在闸门的隔离执行器。
    private static func metadataGatedRunner(
        location: RepositoryLocation,
        tools: URL,
        gate: ProcessGate,
        scriptName: String = "gated-git",
        pathPattern: String? = nil
    ) throws -> GitRunner {
        let matchPrefix = pathPattern.map { "*\($0)*" } ?? "*"

        let script = try writeExecutableScript(
            at: tools.appending(path: scriptName),
            body: """
                #!/bin/sh
                case " $* " in
                    \(matchPrefix)' rev-parse --verify --quiet HEAD '*)
                        if \(gate.armed); then
                            if \(gate.claim); then
                                \(gate.hold)
                            fi
                        fi
                        ;;
                esac
                exec /usr/bin/git "$@"
                """
        )

        return GitRunner(
            location: location,
            executablePath: script.path,
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
            ])
        )
    }

    /// 构造每次调用 Git 时向指定计数文件追加一行记录的隔离执行器。
    private static func countingRunner(
        location: RepositoryLocation,
        tools: URL,
        counterFile: URL,
        scriptName: String
    ) throws -> GitRunner {
        let quotedCounterPath = counterFile.path.replacingOccurrences(of: "'", with: "'\\''")

        let script = try writeExecutableScript(
            at: tools.appending(path: scriptName),
            body: """
                #!/bin/sh
                printf '1\\n' >> '\(quotedCounterPath)'
                exec /usr/bin/git "$@"
                """
        )

        return GitRunner(
            location: location,
            executablePath: script.path,
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
            ])
        )
    }

    /// 构造经本地伪 SSH 通道并在嵌套仓库元数据查询时触发 `core.askPass` 回调的隔离远端连接。
    private static func makeInteractionProbeRemote(
        tools: URL,
        repository: URL,
        shortHome: URL
    ) throws -> RemoteConnection {
        let fakeSSH = try writeExecutableScript(
            at: tools.appending(path: "fake-ssh"),
            body: """
                #!/bin/sh
                last=""
                for arg in "$@"; do
                    last="$arg"
                done
                exec /bin/sh -c "$last"
                """
        )

        // 仅在嵌套仓库元数据查询命令触发远端 `core.askPass` 回调，精确观测 `isInteractive` 标志
        _ = try writeExecutableScript(
            at: tools.appending(path: "git"),
            body: """
                #!/bin/sh
                case " $* " in
                    *subrepo*' rev-parse --verify --quiet HEAD '*)
                        askpass=""
                        for arg in "$@"; do
                            case "$arg" in
                                core.askPass=*)
                                    askpass="${arg#core.askPass=}"
                                    ;;
                            esac
                        done
                        if [ -n "$askpass" ]; then
                            "$askpass" "Password for nested:" >/dev/null 2>&1 || true
                        fi
                        ;;
                esac
                exec /usr/bin/git "$@"
                """
        )

        let remoteEnvironment = [
            "HOME": shortHome.path,
            "PATH": "\(tools.path):/usr/bin:/bin",
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_CONFIG_SYSTEM": "/dev/null",
            "GIT_CONFIG_NOSYSTEM": "1",
        ]

        return RemoteConnection(
            host: "nested-interaction",
            path: repository.path,
            configuration: SSHConfiguration(
                executable: fakeSSH.path,
                remoteEnvironment: remoteEnvironment
            )
        )
    }

    /// 写出具备可执行权限的隔离测试脚本并返回其路径。
    @discardableResult
    private static func writeExecutableScript(at url: URL, body: String) throws -> URL {
        try Data((body + "\n").utf8).write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: url.path)
        return url
    }

    /// 提取当前嵌套仓库详情视图树中的全部 `RemoteSettingRow` 并按标签索引。
    private static func settingRows(of session: RepositorySession) -> [String: RemoteSettingRow] {
        let body = NestedRepositoryDetailView(session: session).body
        let rows = collectViews(ofType: RemoteSettingRow.self, in: body)
        return Dictionary(uniqueKeysWithValues: rows.map { ($0.label, $0) })
    }

    /// 递归遍历 SwiftUI 视图值树，收集指定类型的全部子视图值。
    private static func collectViews<Target>(ofType _: Target.Type, in value: Any) -> [Target] {
        var result: [Target] = []
        collectViews(ofType: Target.self, in: value, into: &result)
        return result
    }

    /// 递归镜像遍历 SwiftUI 组合视图树并按目标类型收集子视图。
    private static func collectViews<Target>(
        ofType _: Target.Type,
        in value: Any,
        into result: inout [Target]
    ) {
        if let matched = value as? Target {
            result.append(matched)
            return
        }

        if let table = value as? any AnySettingTable {
            collectViews(ofType: Target.self, in: table.eraseContent(), into: &result)
            return
        }

        for child in Mirror(reflecting: value).children {
            collectViews(ofType: Target.self, in: child.value, into: &result)
        }
    }
}

// MARK: - AnySettingTable

/// 仅测试用于展开 `SettingTable` 闭包内容以核对明细行。
@MainActor
private protocol AnySettingTable {
    /// 执行 `SettingTable` 的 `@ViewBuilder` 闭包并返回内部视图树。
    func eraseContent() -> Any
}

// MARK: - SettingTable + AnySettingTable

extension SettingTable: AnySettingTable {
    func eraseContent() -> Any { content() }
}
