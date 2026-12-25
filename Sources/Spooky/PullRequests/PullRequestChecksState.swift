import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - PullRequestChecksState

/// 请求的 CI/CD 状态：薄 `@Observable` 桥接至无头 ``HeadlessPullRequestChecksEngine``。
///
/// 列表 4 并发与 60 秒缓存、15 秒轮询、展开项自动刷新（作业结束切日志、跳过收起）与 100 行日志分块均由 Rust 核心实现。
@MainActor
@Observable
final class PullRequestChecksState {
    /// 自动刷新的间隔。
    nonisolated static let refreshInterval = Duration.seconds(15)

    /// 日志逐段显示，一段的行数。
    nonisolated static let logChunkLines = 100

    /// 底层无头 CI/CD 检查状态机。
    @ObservationIgnored
    let core: HeadlessPullRequestChecksEngine

    /// 列表里各请求 CI/CD 的整体状态；没有检查或流水线、还没读到的请求不在其中。
    private(set) var states: [PullRequestID: PullRequestCheckState] = [:]

    /// 所选请求的 CI/CD 状态；还没读到时为 nil。
    private(set) var selected: PullRequestChecks? = nil

    /// 读取所选请求状态的失败；自动刷新失败时已读到的状态保留。
    private(set) var failure: CoreFailure? = nil

    /// 所选请求里展开的各项，按项的身份。
    private(set) var expandedChecks: Set<String> = []

    /// 已读到的日志，按项的身份存放；每项是从头到尾的各段，一段至多 ``logChunkLines`` 行。
    private(set) var logs: [String: [String]] = [:]

    /// 读取日志的失败，按项的身份存放。
    private(set) var logFailures: [String: CoreFailure] = [:]

    /// 已读到的作业步骤，按项的身份存放。
    private(set) var steps: [String: [PullRequestCheckStep]] = [:]

    /// 首次读取作业步骤的失败，按项的身份存放。
    private(set) var stepFailures: [String: CoreFailure] = [:]

    /// 两次自动刷新之间的等待；测试赋值后自动注入 Rust 轮询延时器，零延时驱动真实 Rust 轮询循环。
    @ObservationIgnored
    var wait: @Sendable () async throws -> Void = { try await Task.sleep(for: refreshInterval) } {
        didSet { installCustomPollSleeper() }
    }

    /// 读取列表各行状态的任务，每读到一页请求起一个。
    @ObservationIgnored
    private(set) var listTasks: [Task<Void, Never>] = []

    /// 读取各项日志的任务，按项的身份存放（含 Rust 自动刷新派发的后台读取等待句柄）。
    @ObservationIgnored
    private(set) var logTasks: [String: Task<Void, Never>] = [:]

    /// 正在读取各项步骤的任务，按项的身份存放（含 Rust 自动刷新派发的后台读取等待句柄）。
    @ObservationIgnored
    private(set) var stepTasks: [String: Task<Void, Never>] = [:]

    /// 桥接至 Rust 引擎的活动记账接收端。
    @ObservationIgnored
    private let activitySink: RepositoryActivitiesPullRequestSink

    /// 底层 Rust 状态变更订阅句柄（随对象释放自动注销）。
    @ObservationIgnored
    private var changeSubscription: HeadlessPullRequestSubscription? = nil

    /// 标识由 Rust 自动刷新后台派发、在 Swift 侧挂接等待句柄的步骤任务键集合。
    @ObservationIgnored
    private var rustBridgedStepIDs: Set<String> = []

    /// 标识由 Rust 自动刷新后台派发、在 Swift 侧挂接等待句柄的日志任务键集合。
    @ObservationIgnored
    private var rustBridgedLogIDs: Set<String> = []

    /// 标识每个主动展开任务的代次令牌，避免早退任务误删后续新任务。
    @ObservationIgnored
    private var taskTokens: [String: UUID] = [:]

    /// 正在运行的异步任务，退出仓库前等待它们结束。
    var activeTasks: [Task<Void, Never>] {
        listTasks + Array(logTasks.values) + Array(stepTasks.values)
    }

    /// 创建 CI/CD 检查桥接；会话场景注入主干引擎共享的 ``HeadlessPullRequestChecksEngine``。
    init(
        core: HeadlessPullRequestChecksEngine = HeadlessPullRequestChecksEngine(),
        activities: RepositoryActivities
    ) {
        self.core = core
        activitySink = RepositoryActivitiesPullRequestSink(activities: activities)

        changeSubscription = core.subscribeChanges { [weak self] _ in
            self?.syncFromEngine()
        }

        syncFromEngine()
    }

    /// 日志的各行按 ``logChunkLines`` 行一段接成文字，逐段显示时只排版看得见的几段。
    nonisolated static func chunks(of lines: [String]) -> [String] {
        stride(from: 0, to: lines.count, by: logChunkLines).map {
            lines[$0 ..< min($0 + logChunkLines, lines.count)].joined(separator: "\n")
        }
    }
}

// MARK: - Actions

extension PullRequestChecksState {
    /// 读取一页请求 CI/CD 的整体状态（4 并发、60 秒缓存、整页 1 条 Activity 全部由 Rust 核心管理）。
    func loadStates(
        of requests: [PullRequest],
        restarts: Bool,
        client: HostingClient,
        repository: RepositoryLocation?
    ) {
        if restarts {
            cancelListTasks()
        }

        guard !requests.isEmpty else {
            return
        }

        let task = Task { [weak self] in
            guard let self else {
                return
            }

            await core.executeLoadStates(
                requests: requests,
                restarts: restarts,
                client: client,
                repository: repository,
                activitySink: activitySink
            )

            syncFromEngine()
        }

        listTasks.append(task)
    }

    /// 持续监视所选请求的 CI/CD 状态：仅首次记入 Activity，后续 15 秒轮询与展开刷新全由 Rust 驱动。
    func watch(_ request: PullRequest, client: HostingClient, repository: RepositoryLocation?) async {
        await core.executeWatchChecks(
            request: request,
            client: client,
            repository: repository,
            activitySink: activitySink
        )

        syncFromEngine()
    }

    /// 展开或收起所选请求中的一项检查。
    func setExpanded(
        _ expanded: Bool,
        _ check: PullRequestCheck,
        client: HostingClient,
        repository: RepositoryLocation?
    ) {
        guard expanded else {
            collapse(check.id)
            return
        }

        guard
            let current = selected?.items.first(where: { $0.id == check.id }),
            current.isExpandable
        else {
            return
        }

        let id = current.id

        if current.logPath != nil {
            logTasks.removeValue(forKey: id)?.cancel()
            rustBridgedLogIDs.remove(id)

            let token = UUID()

            let task = Task { [weak self] in
                guard let self else {
                    return
                }

                await core.executeSetExpanded(
                    checkID: id,
                    expanded: true,
                    client: client,
                    repository: repository,
                    activitySink: activitySink
                )

                syncFromEngine()
                clearTask(id: id, isLog: true, token: token)
            }

            trackTask(task, id: id, isLog: true, token: token)
        } else {
            guard stepTasks[id] == nil else {
                return
            }

            rustBridgedStepIDs.remove(id)

            let token = UUID()

            let task = Task { [weak self] in
                guard let self else {
                    return
                }

                await core.executeSetExpanded(
                    checkID: id,
                    expanded: true,
                    client: client,
                    repository: repository,
                    activitySink: activitySink
                )

                syncFromEngine()
                clearTask(id: id, isLog: false, token: token)
            }

            trackTask(task, id: id, isLog: false, token: token)
        }
    }

    /// 换一个所选请求或离开 CI/CD 分段时，取消读取并清掉详情状态。
    func clearSelected() {
        cancelExpandedTasks()
        core.clearSelected()
        syncFromEngine()
    }

    /// 关闭仓库或换远端时清空并取消列表各行的读取。
    func close() {
        cancelListTasks()
        cancelExpandedTasks()
        core.close()
        syncFromEngine()
    }
}

// MARK: - Engine Sync & Private

extension PullRequestChecksState {
    /// 从底层无头引擎同步全部 `@Observable` 镜像属性并对齐后台展开任务句柄。
    func syncFromEngine() {
        activitySink.drain()

        let snapshot = core.snapshot
        states = snapshot.states
        selected = snapshot.selected
        failure = snapshot.failure?.coreFailure
        expandedChecks = snapshot.expandedChecks
        logs = snapshot.logs
        logFailures = snapshot.logFailures.mapValues(\.coreFailure)
        steps = snapshot.steps
        stepFailures = snapshot.stepFailures.mapValues(\.coreFailure)

        reconcileRustExpandedTasks(
            activeStepIDs: snapshot.activeStepIDs,
            activeLogIDs: snapshot.activeLogIDs
        )
    }

    /// 将自定义 `wait` 闭包安装到 Rust 轮询延时器；每次停顿前先在 `@MainActor` 同步最新快照消除竞态。
    private func installCustomPollSleeper() {
        let customWait = wait

        core.setPollSleeper { [weak self] in
            await MainActor.run {
                self?.syncFromEngine()
            }

            try await customWait()
        }
    }

    /// 立即收起单项检查并取消其读取任务。
    private func collapse(_ id: String) {
        logTasks.removeValue(forKey: id)?.cancel()
        stepTasks.removeValue(forKey: id)?.cancel()
        rustBridgedLogIDs.remove(id)
        rustBridgedStepIDs.remove(id)
        core.collapse(checkID: id)
        syncFromEngine()
    }

    /// 登记由用户主动展开创建的 Swift 异步任务。
    private func trackTask(_ task: Task<Void, Never>, id: String, isLog: Bool, token: UUID) {
        let key = (isLog ? "log:" : "step:") + id
        taskTokens[key] = token

        if isLog {
            logTasks[id] = task
        } else {
            stepTasks[id] = task
        }
    }

    /// 仅当任务令牌仍匹配时清除已结束的主动展开任务。
    private func clearTask(id: String, isLog: Bool, token: UUID) {
        let key = (isLog ? "log:" : "step:") + id

        guard taskTokens[key] == token else {
            return
        }

        taskTokens[key] = nil

        if isLog {
            logTasks[id] = nil
        } else {
            stepTasks[id] = nil
        }
    }

    /// 为 Rust 自动刷新后台派发的步骤 / 日志读取维护可等待的任务句柄，并在完成后及时回收。
    private func reconcileRustExpandedTasks(activeStepIDs: Set<String>, activeLogIDs: Set<String>) {
        for id in rustBridgedStepIDs where !activeStepIDs.contains(id) {
            rustBridgedStepIDs.remove(id)
            stepTasks[id] = nil
        }

        for id in activeStepIDs where stepTasks[id] == nil {
            rustBridgedStepIDs.insert(id)
            stepTasks[id] = Task { [weak self] in
                guard let self else {
                    return
                }

                await core.drainExpandedTasks()
                syncFromEngine()
            }
        }

        for id in rustBridgedLogIDs where !activeLogIDs.contains(id) {
            rustBridgedLogIDs.remove(id)
            logTasks[id] = nil
        }

        for id in activeLogIDs where logTasks[id] == nil {
            rustBridgedLogIDs.insert(id)
            logTasks[id] = Task { [weak self] in
                guard let self else {
                    return
                }

                await core.drainExpandedTasks()
                syncFromEngine()
            }
        }
    }

    /// 取消全部列表读取任务。
    private func cancelListTasks() {
        for task in listTasks {
            task.cancel()
        }

        listTasks = []
    }

    /// 取消全部展开项的步骤与日志读取任务。
    private func cancelExpandedTasks() {
        taskTokens = [:]

        for task in logTasks.values {
            task.cancel()
        }

        for task in stepTasks.values {
            task.cancel()
        }

        logTasks = [:]
        stepTasks = [:]
        rustBridgedLogIDs = []
        rustBridgedStepIDs = []
    }
}
