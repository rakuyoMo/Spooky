import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters

// MARK: - RepositoryWorktreeState

/// 一个仓库窗口的工作树清单；过期请求的结果不能倒灌。
@MainActor
@Observable
final class RepositoryWorktreeState {
    /// 最近一次读取的全部工作树，第一个是主工作树。
    private(set) var items: [Worktree] = []

    /// 第一次读取完成前不显示空状态。
    private(set) var isLoaded = false

    /// 最近一次读取清单的失败。
    private(set) var failure: CoreFailure? = nil

    /// 工作树详情里显示的工作树路径。
    var selectedPath: String? = nil

    /// 工作树的对话框由窗口呈现。
    @ObservationIgnored
    var onRequest: ((WorktreeRequest) -> Void)? = nil

    /// 每次读到清单后调用，会话据此查找服务器仓库与工作树在这台 Mac 上的挂载位置；读到清单说明这时连得上 B。
    @ObservationIgnored
    var onLoad: (() -> Void)? = nil

    /// 清单读取任务。
    private var task: Task<Void, Never>? = nil

    /// 请求代数，写入或关闭后递增，旧请求的结果被丢弃。
    private var generation = 0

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
        Dictionary(
            others.compactMap { worktree in worktree.branch.map { ($0, worktree) } },
            uniquingKeysWith: { first, _ in first }
        )
    }

    /// 一个仓库之外的工作树，按名称排序：去掉这个仓库自己与裸仓库；仓库窗口的侧边栏与仓库管理的列表都按它列出。
    ///
    /// - Parameter items: 在这个仓库里读到的全部工作树。
    static func others(of items: [Worktree]) -> [Worktree] {
        items
            .filter { !$0.isCurrent && !$0.isBare }
            .sorted { $0.name.localizedStandardCompare($1.name) == .orderedAscending }
    }

    /// 读取工作树清单；正在读取时不重复发起。
    ///
    /// - Parameter records: 是否记进 Activity；自动刷新引起的重读不记。
    func refresh(runner: GitRunner, records: Bool = true) {
        guard task == nil else { return }

        let request = generation
        let activities = activities

        task = Task { [weak self] in
            do {
                let worktrees = try await activities.recordRead(
                    [.read(.worktrees)],
                    in: runner.location,
                    records: records
                ) {
                    try await RepositoryWorktrees(runner: runner).list()
                }

                guard let self, generation == request, !Task.isCancelled else { return }

                items = worktrees
                failure = nil
                onLoad?()
            } catch {
                guard let self, generation == request, !Task.isCancelled else { return }
                failure = CoreFailure(error: error, opening: false, location: runner.location)
            }

            guard let self, generation == request else { return }
            isLoaded = true
            task = nil
        }
    }

    /// 等工作树清单及其接力读取全部结束。
    func waitForRefresh() async {
        while let task {
            await task.value
        }
    }

    /// 写入前取消读取，避免旧清单在写入后覆盖新快照。
    func suspend() {
        generation += 1
        task?.cancel()
        task = nil
    }

    /// 关闭仓库时清除全部快照。
    func close() {
        suspend()
        items = []
        isLoaded = false
        failure = nil
        selectedPath = nil
    }
}
