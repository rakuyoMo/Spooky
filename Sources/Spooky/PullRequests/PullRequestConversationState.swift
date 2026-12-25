import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - PullRequestConversationState

/// 比较范围里的全部提交与参与者，以及各请求在讨论里的选择与提交组的折叠：薄 `@Observable` 桥接至无头 ``HeadlessPullRequestConversationEngine``。
@MainActor
@Observable
final class PullRequestConversationState {
    /// 底层无头讨论状态机。
    @ObservationIgnored
    let core: HeadlessPullRequestConversationEngine

    /// 比较范围里的全部提交，按拓扑序从新到旧；还没读完、需要获取或比较没打开时为 nil。
    private(set) var commits: [HistoryCommit]? = nil

    /// 比较范围里提交的作者，按提交数从多到少；还没读完、需要获取或比较没打开时为 nil。
    private(set) var contributors: [FileContributor]? = nil

    /// 读取任务，关闭或换一组版本时取消。
    @ObservationIgnored
    private var task: Task<Void, Never>? = nil

    /// 底层 Rust 状态变更订阅句柄（随对象释放自动注销）。
    @ObservationIgnored
    private var changeSubscription: HeadlessPullRequestSubscription? = nil

    /// 正在运行的异步任务，退出仓库前等待其结束。
    var activeTasks: [Task<Void, Never>] {
        [task].compactMap { $0 }
    }

    /// 创建讨论状态桥接；会话场景注入主干引擎共享的 ``HeadlessPullRequestConversationEngine``。
    init(core: HeadlessPullRequestConversationEngine = HeadlessPullRequestConversationEngine()) {
        self.core = core

        changeSubscription = core.subscribeChanges { [weak self] _ in
            self?.syncFromEngine()
        }

        syncFromEngine()
    }

    /// 读出比较范围里的全部提交与参与者；读完之前保留上一次的结果，重新读取同一个请求时讨论不闪动。
    func load(base: String, target: String, runner: GitRunner) {
        task?.cancel()

        task = Task { [weak self] in
            guard let self else {
                return
            }

            await core.executeLoad(base: base, target: target, runner: runner)
            syncFromEngine()
        }
    }

    /// 读取指定请求在讨论里选中的行键集合。
    func selection(for id: PullRequestID) -> Set<PullRequestConversationItem.Key> {
        Set(core.selection(for: id).map(PullRequestConversationItem.Key.init(headless:)))
    }

    /// 保存指定请求在讨论里选中的行键集合。
    func setSelection(_ keys: Set<PullRequestConversationItem.Key>, for id: PullRequestID) {
        core.setSelection(keys.map(\.headless), for: id)
    }

    /// 读取指定请求折叠着的提交组日期集合（按各组所在日的零点时间戳）。
    func collapsedGroups(for id: PullRequestID) -> Set<Date> {
        Set(core.collapsedGroups(for: id).map { Date(timeIntervalSince1970: TimeInterval($0)) })
    }

    /// 更新指定请求某个提交组的折叠状态。
    func setCollapsed(_ collapsed: Bool, day: Date, for id: PullRequestID) {
        let dayEpochSecs = Int64(day.timeIntervalSince1970.rounded())
        var current = core.collapsedGroups(for: id)

        if collapsed {
            current.insert(dayEpochSecs)
        } else {
            current.remove(dayEpochSecs)
        }

        core.setCollapsedGroups(current, for: id)
    }

    /// 从底层无头引擎同步提交与参与者镜像属性。
    func syncFromEngine() {
        let snapshot = core.snapshot
        commits = snapshot.commits
        contributors = snapshot.contributors
    }

    /// 不再列出提交与参与者并取消读取；选择与折叠的记忆保留在底层状态机内。
    func close() {
        task?.cancel()
        task = nil
        core.close()
        syncFromEngine()
    }
}
