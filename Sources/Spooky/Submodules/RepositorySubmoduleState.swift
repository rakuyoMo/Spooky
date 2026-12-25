import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - RepositorySubmoduleState

/// 一个仓库窗口的子模块清单、各子模块的工作区概况与父仓库位置：薄 `@Observable` 桥接至无头 ``HeadlessSubmoduleStateEngine``。
@MainActor
@Observable
final class RepositorySubmoduleState {
    /// 底层无头子模块状态机。
    @ObservationIgnored
    let core: HeadlessSubmoduleStateEngine

    /// 最近一次读取的子模块，按路径排序。
    private(set) var items: [Submodule] = []

    /// 已检出子模块的工作区概况，按路径保存；读不到的不在其中。
    private(set) var summaries: [String: SubmoduleSummary] = [:]

    /// 已检出子模块里可以检出的分支与标签，按路径保存，右键菜单的 Checkout Revision 使用。
    private(set) var revisions: [String: [SubmoduleRevision]] = [:]

    /// 本仓库作为子模块时父仓库工作区的绝对路径；不是子模块时为 nil。
    private(set) var superproject: String? = nil

    /// 第一次读取完成前不显示空状态。
    private(set) var isLoaded = false

    /// 最近一次读取清单的失败。
    private(set) var failure: CoreFailure? = nil

    /// 子模块详情里显示的子模块路径。
    var selectedPath: String? = nil {
        didSet { core.setSelectedPath(selectedPath) }
    }

    /// 刚结束的写操作改动了指针、还没有更新的已初始化子模块，写入结束后询问是否更新。
    @ObservationIgnored
    var outdated: [Submodule]? = nil

    /// 子模块的对话框与询问由窗口呈现。
    @ObservationIgnored
    var onRequest: ((SubmoduleRequest) -> Void)? = nil

    /// 清单与概况的读取任务。
    private var task: Task<Void, Never>? = nil

    /// 清单与概况的读取记进的 Activity 列表，由会话设成它自己的列表。
    @ObservationIgnored
    var activities = RepositoryActivities()

    /// 详情里显示的子模块；已不存在时为 nil。
    var selected: Submodule? {
        selectedPath.flatMap { path in items.first { $0.path == path } }
    }

    /// 已初始化、写入前后用来比较指针的子模块。
    var initialized: [Submodule] {
        items.filter(\.isInitialized)
    }

    /// 正在运行的读取任务，退出前等待它们结束。
    var activeTasks: [Task<Void, Never>] {
        [task].compactMap { $0 }
    }

    /// 创建子模块状态桥接；会话场景注入句柄共享的无头子模块状态机。
    init(core: HeadlessSubmoduleStateEngine = HeadlessSubmoduleStateEngine()) {
        self.core = core
    }

    /// 读取清单、父仓库位置与已检出子模块的概况；正在读取时不重复发起。
    ///
    /// - Parameter records: 是否记进 Activity；自动刷新引起的重读不记。
    func refresh(runner: GitRunner, records: Bool = true) {
        guard let ticket = core.beginRefresh() else { return }

        task = Task { [weak self] in
            await self?.performRefresh(runner: runner, ticket: ticket, records: records)
        }
    }

    /// 异步执行子模块刷新并在主线程同步结果与活动记录。
    private func performRefresh(
        runner: GitRunner,
        ticket: HeadlessSubmoduleRefreshTicket,
        records: Bool
    ) async {
        let core = core
        let activities = activities
        let location = runner.location

        do {
            let prepared = try await activities.recordRead(
                [.read(.submodules)],
                in: location,
                records: records,
                results: { loaded in
                    let items = ActivityInventory.submodules(
                        loaded.items,
                        summaries: loaded.summaries
                    )
                    let counts = await activities.changes(of: .submodules, items: items, in: location)

                    return [.readChanges(counts)]
                }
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
            summaries = outcome.summaries
            revisions = outcome.revisions
            superproject = outcome.superproject
            failure = nil
        } catch {
            let cancelled = Task.isCancelled
                || error is CancellationError
                || ((error as? GitError)?.isCancelled ?? false)

            let stillValid = core.failRefreshRead(ticket: ticket, cancelled: cancelled)

            guard stillValid, core.isGenerationCurrent(ticket.generation), !cancelled else { return }

            failure = CoreFailure(error: error, opening: false, location: runner.location)
        }

        guard core.isGenerationCurrent(ticket.generation) else { return }

        isLoaded = true
        task = nil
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
        summaries = [:]
        revisions = [:]
        superproject = nil
        isLoaded = false
        failure = nil
        selectedPath = nil
        outdated = nil
    }
}
