import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - RepositoryNestedRepositoryState

/// 一个仓库窗口的嵌套仓库清单：薄 `@Observable` 桥接至无头 ``HeadlessNestedRepositoryStateEngine``。
@MainActor
@Observable
final class RepositoryNestedRepositoryState {
    /// 底层无头嵌套仓库状态机。
    @ObservationIgnored
    let core: HeadlessNestedRepositoryStateEngine

    /// 最近一次读取的全部嵌套仓库，按相对路径自然升序排列。
    private(set) var items: [NestedRepository] = []

    /// 第一次读取完成前不显示空状态。
    private(set) var isLoaded = false

    /// 最近一次读取清单的失败。
    private(set) var failure: CoreFailure? = nil

    /// 详情里显示的嵌套仓库相对路径。
    var selectedPath: String? = nil {
        didSet { core.setSelectedPath(selectedPath) }
    }

    /// 清单读取任务。
    private var task: Task<Void, Never>? = nil

    /// 每次启动读取任务或挂起时递增，用于标识当前活跃任务归属。
    private var activeTaskID: UInt64 = 0

    /// 扫描在途期间等待衔接补跑的单槽位请求。
    private var pendingRefresh: PendingRefresh? = nil

    /// 清单的读取记进的 Activity 列表，由会话设成它自己的列表。
    @ObservationIgnored
    var activities = RepositoryActivities()

    /// 详情里显示的嵌套仓库；已不存在时为 nil。
    var selected: NestedRepository? {
        selectedPath.flatMap { path in items.first { $0.relativePath == path } }
    }

    /// 正在运行的读取任务，退出前等待它们结束。
    var activeTasks: [Task<Void, Never>] {
        [task].compactMap { $0 }
    }

    /// 创建嵌套仓库状态桥接；会话场景注入句柄共享的无头状态机。
    init(core: HeadlessNestedRepositoryStateEngine = HeadlessNestedRepositoryStateEngine()) {
        self.core = core
    }

    /// 读取嵌套仓库清单；在途期间将后续请求合入单槽位，待当前读取结束后衔接补跑。
    ///
    /// - Parameter records: 是否记进 Activity；自动刷新引起的重读不记。
    func refresh(runner: GitRunner, records: Bool = true) {
        guard let ticket = core.beginRefresh() else {
            enqueuePendingRefresh(runner: runner, records: records)
            return
        }

        // 外部直启新刷新说明底层单飞占位已释放，清理旧代次遗留的待补跑并取消被取代的旧任务
        pendingRefresh = nil
        task?.cancel()
        startRefresh(runner: runner, ticket: ticket, records: records)
    }

    /// 等嵌套仓库清单读取及衔接补跑全部结束。
    func waitForRefresh() async {
        while let task {
            await task.value
        }
    }

    /// 写入前取消读取并清空待补跑槽位，避免旧清单在写入后覆盖新快照。
    func suspend() {
        activeTaskID &+= 1
        pendingRefresh = nil
        core.suspend()
        task?.cancel()
        task = nil
    }

    /// 关闭仓库时清除全部快照。
    func close() {
        suspend()
        core.close()
        items = []
        isLoaded = false
        failure = nil
        selectedPath = nil
    }
}

// MARK: - Private

extension RepositoryNestedRepositoryState {
    /// 扫描在途期间缓存并合并的单槽位补跑请求。
    private struct PendingRefresh {
        /// 补跑使用的执行器；合并时保留允许交互的执行器。
        let runner: GitRunner

        /// 补跑是否记入 Activity；合并时只要任一请求要求记账即保留 true。
        let records: Bool

        /// 请求入队时底层无头状态机的观察代次，用于校验补跑归属当前代次。
        let generation: UInt64
    }

    /// 将在途期间到达的刷新请求合入单槽位：仅在同代次内合并记账与交互权限，
    /// 过期槽位直接以当前代次的新请求替换。
    private func enqueuePendingRefresh(runner: GitRunner, records: Bool) {
        let currentGeneration = UInt64(clamping: core.snapshot.generation)

        if
            let existing = pendingRefresh,
            existing.generation == currentGeneration,
            core.isGenerationCurrent(existing.generation)
        {
            let mergedRunner = existing.runner.allowsInteraction && !runner.allowsInteraction
                ? existing.runner
                : runner

            pendingRefresh = PendingRefresh(
                runner: mergedRunner,
                records: existing.records || records,
                generation: currentGeneration
            )
        } else {
            pendingRefresh = PendingRefresh(
                runner: runner,
                records: records,
                generation: currentGeneration
            )
        }
    }

    /// 分配递增任务标识并启动一轮嵌套仓库后台读取。
    private func startRefresh(
        runner: GitRunner,
        ticket: HeadlessNestedRepositoryRefreshTicket,
        records: Bool
    ) {
        activeTaskID &+= 1
        let taskID = activeTaskID

        task = Task { [weak self] in
            await self?.performRefresh(
                taskID: taskID,
                runner: runner,
                ticket: ticket,
                records: records
            )
        }
    }

    /// 异步执行嵌套仓库清单读取并在主线程提交结果，所有分支均汇入统一收尾逻辑。
    private func performRefresh(
        taskID: UInt64,
        runner: GitRunner,
        ticket: HeadlessNestedRepositoryRefreshTicket,
        records: Bool
    ) async {
        let core = core
        let activities = activities
        var markLoaded = false

        do {
            // 后台读取阶段不持锁修改状态机，并通过取消令牌与外层任务联动
            let prepared = try await activities.recordRead(
                [.read(.nestedRepositories)],
                in: runner.location,
                records: records
            ) {
                try await runner.withHistoryFFI { ffiRunner, token in
                    try await core.prepareRefreshRead(
                        runner: ffiRunner,
                        ticket: ticket,
                        cancelToken: token
                    )
                }
            }

            if Task.isCancelled {
                _ = core.failRefreshRead(ticket: ticket, cancelled: true)
            } else {
                // 回到主线程校验代次与票据身份后原子提交最新清单
                let outcome = core.commitRefreshRead(
                    ticket: ticket,
                    prepared: prepared,
                    cancelled: false
                )

                if outcome.applied {
                    items = outcome.items
                    failure = nil
                    markLoaded = true
                }
            }
        } catch {
            let cancelled = Task.isCancelled
                || error is CancellationError
                || ((error as? GitError)?.isCancelled ?? false)

            let stillValid = core.failRefreshRead(ticket: ticket, cancelled: cancelled)

            if stillValid, core.isGenerationCurrent(ticket.generation), !cancelled {
                failure = CoreFailure(error: error, opening: false, location: runner.location)
                markLoaded = true
            }
        }

        finishRefresh(taskID: taskID, ticket: ticket, markLoaded: markLoaded)
    }

    /// 统一收尾一次刷新任务：仅当仍为当前活跃任务时更新加载态，并原子衔接待补跑或释放任务句柄。
    private func finishRefresh(
        taskID: UInt64,
        ticket: HeadlessNestedRepositoryRefreshTicket,
        markLoaded: Bool
    ) {
        guard activeTaskID == taskID else {
            return
        }

        let generationCurrent = core.isGenerationCurrent(ticket.generation)

        // 无条件取出并清空待补跑槽位，确保离开当前任务时不会遗留跨代次待补跑请求
        let pending = pendingRefresh
        pendingRefresh = nil

        if markLoaded, generationCurrent {
            isLoaded = true
        }

        if
            generationCurrent,
            let pending,
            pending.generation == ticket.generation,
            core.isGenerationCurrent(ticket.generation),
            let nextTicket = core.beginRefresh()
        {
            startRefresh(
                runner: pending.runner,
                ticket: nextTicket,
                records: pending.records
            )
            return
        }

        task = nil
    }
}
