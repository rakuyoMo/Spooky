import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - RepositoryWorktreeState

/// 一个仓库窗口的工作树清单：薄 `@Observable` 桥接至无头 ``HeadlessWorktreeStateEngine``。
@MainActor
@Observable
final class RepositoryWorktreeState {
    /// 底层无头工作树状态机。
    @ObservationIgnored
    let core: HeadlessWorktreeStateEngine

    /// 最近一次读取的全部工作树，第一个是主工作树。
    private(set) var items: [Worktree] = []

    /// 第一次读取完成前不显示空状态。
    private(set) var isLoaded = false

    /// 最近一次读取清单的失败。
    private(set) var failure: CoreFailure? = nil

    /// 工作树详情里显示的工作树路径。
    var selectedPath: String? = nil {
        didSet { core.setSelectedPath(selectedPath) }
    }

    /// 工作树的对话框由窗口呈现。
    @ObservationIgnored
    var onRequest: ((WorktreeRequest) -> Void)? = nil

    /// 每次读到清单后调用，会话据此查找服务器仓库与工作树在这台 Mac 上的挂载位置；读到清单说明这时连得上 B。
    @ObservationIgnored
    var onLoad: (() -> Void)? = nil

    /// 清单读取任务。
    private var task: Task<Void, Never>? = nil

    /// 清单的读取记进的 Activity 列表，由会话设成它自己的列表。
    @ObservationIgnored
    var activities = RepositoryActivities()

    /// 除本窗口仓库之外的工作树，按名称排序；侧边栏与快捷操作列出这些。
    var others: [Worktree] {
        Self.others(of: items)
    }

    /// 详情里显示的工作树；已不存在时为 nil。
    var selected: Worktree? {
        selectedPath.flatMap { path in items.first { $0.path == path } }
    }

    /// 在别的工作树里检出的分支：完整引用名对应那个工作树。
    var branchWorktrees: [String: Worktree] {
        _ = items
        return core.branchWorktrees
    }

    /// 正在运行的读取任务，退出前等待它们结束。
    var activeTasks: [Task<Void, Never>] {
        [task].compactMap { $0 }
    }

    /// 创建工作树状态桥接；会话场景注入句柄共享的无头工作树状态机。
    init(core: HeadlessWorktreeStateEngine = HeadlessWorktreeStateEngine()) {
        self.core = core
    }

    /// 一个仓库之外的工作树，按名称排序：去掉这个仓库自己与裸仓库；仓库窗口的侧边栏与仓库管理的列表都按它列出。
    ///
    /// - Parameter items: 在这个仓库里读到的全部工作树。
    static func others(of items: [Worktree]) -> [Worktree] {
        HeadlessWorktreeStateEngine.others(of: items)
    }

    /// 读取工作树清单；正在读取时不重复发起。
    ///
    /// - Parameter records: 是否记进 Activity；自动刷新引起的重读不记。
    func refresh(runner: GitRunner, records: Bool = true) {
        guard let ticket = core.beginRefresh() else { return }

        task = Task { [weak self] in
            await self?.performRefresh(runner: runner, ticket: ticket, records: records)
        }
    }

    /// 异步执行工作树清单读取并在主线程提交结果。
    private func performRefresh(
        runner: GitRunner,
        ticket: HeadlessWorktreeRefreshTicket,
        records: Bool
    ) async {
        let core = core
        let activities = activities

        do {
            let prepared = try await activities.recordRead(
                [.read(.worktrees)],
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

            guard !Task.isCancelled else {
                _ = core.failRefreshRead(ticket: ticket, cancelled: true)
                return
            }

            let outcome = core.commitRefreshRead(
                ticket: ticket,
                prepared: prepared,
                cancelled: false
            )

            guard outcome.applied else { return }

            items = outcome.items
            failure = nil
            onLoad?()
        } catch {
            let cancelled = Task.isCancelled
                || error is CancellationError
                || ((error as? GitError)?.isCancelled ?? false)

            let stillValid = core.failRefreshRead(ticket: ticket, cancelled: cancelled)

            guard stillValid, core.isGenerationCurrent(ticket.generation), !cancelled else {
                return
            }

            failure = CoreFailure(error: error, opening: false, location: runner.location)
        }

        guard core.isGenerationCurrent(ticket.generation) else { return }

        isLoaded = true
        task = nil
    }

    /// 等工作树清单及其接力读取全部结束。
    func waitForRefresh() async {
        while let task {
            await task.value
        }
    }

    /// 写入前取消读取，避免旧清单在写入后覆盖新快照。
    func suspend() {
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
