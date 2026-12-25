import Foundation
import SpookyDomain
import SpookyMacAdapters

// MARK: - Conflict Statuses

extension RepositoryPullRequestState {
    /// 返回界面应展示的有效冲突状态；非打开状态统一返回 `.unknown`，其余优先读取同步自 Rust 引擎的本地投影。
    ///
    /// - Parameter request: 目标请求。
    func effectiveConflictStatus(for request: PullRequest) -> PullRequestConflictStatus {
        guard request.state == .open else {
            return .unknown
        }

        if let cached = conflictStatuses[request.id], cached != .unknown {
            return cached
        }

        return request.conflictStatus
    }

    /// 列表加载完一页请求后委托 Rust 核心同步已知冲突状态，并以 4 并发 + 60 秒缓存探测未知开放请求。
    ///
    /// 后台每探测完一条请求，Rust 状态变更监听都会立即触发 `@MainActor` 镜像刷新。
    ///
    /// - Parameters:
    ///   - requests: 刚读到的一页请求。
    ///   - restarts: 是否从头刷新列表；为 true 时取消上一轮未完成的查询任务。
    ///   - client: 托管服务接口客户端。
    func loadConflictStatuses(
        of requests: [PullRequest],
        restarts: Bool,
        client: HostingClient
    ) {
        if restarts {
            cancelConflictTasks()
        }

        guard !requests.isEmpty else {
            return
        }

        let task = Task { [weak self] in
            guard let self else {
                return
            }

            await core.executeRefreshConflicts(
                requests: requests,
                restarts: restarts,
                client: client
            )

            syncFromEngine()
        }

        conflictTasks.append(task)
    }

    /// 取消所有后台冲突读取任务，并清空缓存的冲突状态与节流记录。
    func clearConflicts() {
        cancelConflictTasks()
        core.clearConflicts()
        syncFromEngine()
    }

    /// 供测试或外部回写单个请求的合并冲突状态并刷新镜像。
    func storeConflictStatus(_ status: PullRequestConflictStatus, for id: PullRequestID) {
        core.setConflictStatus(status, for: id)
        syncFromEngine()
    }

    /// 取消全部已登记的后台冲突读取任务。
    func cancelConflictTasks() {
        for task in conflictTasks {
            task.cancel()
        }

        conflictTasks = []
    }
}
