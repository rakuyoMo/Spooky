import Foundation
import SpookyMacAdapters

// MARK: - RepositoryPullRequestState.ConflictLoading

extension RepositoryPullRequestState {
    /// 列表请求冲突状态的后台读取任务与 60 秒节流缓存。
    @MainActor
    final class ConflictLoading {
        /// 单次请求冲突状态读取时的提交指纹与完成时刻。
        struct Reading {
            /// 读取时源分支的最新提交哈希。
            let sourceSHA: String

            /// 读取时目标分支的最新提交哈希。
            let targetSHA: String

            /// 读取完成的时刻。
            let date: Date
        }

        /// 列表里同时查询冲突状态的并发上限。
        static let concurrency = 4

        /// 正在运行的列表冲突查询任务，换远端或关闭仓库时统一取消。
        var conflictTasks: [Task<Void, Never>] = []

        /// 各请求上次读到冲突状态时的分支提交与时刻，避免 60 秒内重复请求。
        var conflictReadings: [PullRequestID: Reading] = [:]

        /// 列表重置、换远端或关闭仓库时递增，丢弃迟到的响应结果。
        var conflictGeneration = 0
    }
}

// MARK: - Conflict Statuses

extension RepositoryPullRequestState {
    /// 返回界面应展示的有效冲突状态；非打开状态统一返回 `.unknown`。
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

    /// 列表加载完一页请求后同步直接带回的冲突状态，并为其余状态未知的打开请求按并发上限 4 启动后台懒加载。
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

        let now = Date()
        var pending: [PullRequest] = []

        for request in requests where request.state == .open {
            if request.conflictStatus != .unknown {
                storeConflictStatus(request.conflictStatus, for: request.id)

                conflictLoading.conflictReadings[request.id] = ConflictLoading.Reading(
                    sourceSHA: request.source.sha,
                    targetSHA: request.target.sha,
                    date: now
                )

                continue
            }

            if
                let reading = conflictLoading.conflictReadings[request.id],
                reading.sourceSHA == request.source.sha,
                reading.targetSHA == request.target.sha,
                now.timeIntervalSince(reading.date) < 60
            {
                continue
            }

            pending.append(request)
        }

        guard !pending.isEmpty else {
            return
        }

        let generation = conflictLoading.conflictGeneration

        conflictLoading.conflictTasks.append(
            Task { [weak self] in
                await self?.readConflictStatuses(
                    of: pending,
                    client: client,
                    generation: generation
                )
            }
        )
    }

    /// 取消所有后台冲突读取任务，并清空缓存的冲突状态与节流记录。
    func clearConflicts() {
        cancelConflictTasks()
        conflictLoading.conflictReadings = [:]
        resetConflictStatuses()
    }
}

// MARK: - Private

extension RepositoryPullRequestState {
    /// 单个请求冲突读取的静默结果。
    private typealias ConflictResult = (request: PullRequest, loaded: PullRequest?)

    /// 静默读取单个请求的详情以取回合并冲突状态；失败时返回 nil，不触发弹窗或错误态。
    private nonisolated static func fetchConflictDetail(
        of request: PullRequest,
        client: HostingClient
    ) async -> ConflictResult {
        let loaded = try? await client.pullRequest(request.id)
        return (request, loaded)
    }

    /// 以并发上限 4 逐个读取列表请求的详情并回写有效冲突状态。
    private func readConflictStatuses(
        of requests: [PullRequest],
        client: HostingClient,
        generation: Int
    ) async {
        await withTaskGroup(of: ConflictResult.self) { group in
            var remaining = requests.makeIterator()

            // 先装入不超过并发上限的初始任务，后续每完成一个补进下一个
            for _ in 0 ..< ConflictLoading.concurrency {
                guard let request = remaining.next() else {
                    break
                }

                group.addTask {
                    await Self.fetchConflictDetail(of: request, client: client)
                }
            }

            for await result in group {
                if Task.isCancelled || generation != conflictLoading.conflictGeneration {
                    group.cancelAll()
                    break
                }

                if let next = remaining.next() {
                    group.addTask {
                        await Self.fetchConflictDetail(of: next, client: client)
                    }
                }

                recordConflictResult(result, generation: generation)
            }
        }
    }

    /// 校对代次后写入单个请求的冲突读取结果与节流时间。
    private func recordConflictResult(_ result: ConflictResult, generation: Int) {
        guard generation == conflictLoading.conflictGeneration, let loaded = result.loaded else {
            return
        }

        conflictLoading.conflictReadings[result.request.id] = ConflictLoading.Reading(
            sourceSHA: result.request.source.sha,
            targetSHA: result.request.target.sha,
            date: Date()
        )

        if loaded.conflictStatus != .unknown {
            storeConflictStatus(loaded.conflictStatus, for: loaded.id)
        }

        replaceItemIfPresent(loaded)
    }

    /// 取消进行中的冲突查询任务并递增代次以作废迟到响应。
    private func cancelConflictTasks() {
        conflictLoading.conflictGeneration += 1

        for task in conflictLoading.conflictTasks {
            task.cancel()
        }

        conflictLoading.conflictTasks = []
    }
}
