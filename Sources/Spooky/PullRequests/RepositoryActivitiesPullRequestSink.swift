import Foundation
import SpookyDomain
import SpookyServices
import Synchronization

// MARK: - RepositoryActivitiesPullRequestSink

/// 将 Rust Pull Request / CI 状态机发出的活动记账回调桥接到应用层的 ``RepositoryActivities``。
///
/// 通过互斥队列保证 `begin` 与 `finish` 跨线程严格按序抵达 `@MainActor`，实时展示进行中条目并写入结构化失败日志。
final class RepositoryActivitiesPullRequestSink: PullRequestActivitySink, Sendable {
    /// 跨线程排队的记账事件。
    private enum Event: Sendable {
        /// 开始一条 Service 活动记录。
        case begin(
            token: UInt64,
            operation: OperationDescriptor,
            repository: RepositoryLocation?,
            started: Date
        )

        /// 结束对应令牌的活动记录。
        case finish(
            token: UInt64,
            cancelled: Bool,
            failure: HeadlessPullRequestFailure?
        )
    }

    /// 受互斥锁保护的令牌发号器与待处理事件队列。
    private struct QueueState: Sendable {
        /// 下一个分配的不透明令牌。
        var nextToken: UInt64 = 1

        /// 等待派发至 `@MainActor` 的事件。
        var events: [Event] = []
    }

    /// 跨线程同步队列。
    private let queue = Mutex(QueueState())

    /// 目标活动记录存储。
    private let activities: RepositoryActivities

    /// 当前进行中、尚未结束的活动映射（仅在 `@MainActor` 访问）。
    @MainActor
    private var active: [UInt64: RepositoryActivity] = [:]

    /// 绑定所属仓库会话共用的活动列表。
    init(activities: RepositoryActivities) {
        self.activities = activities
    }

    /// 登记一条进行中的托管服务请求并返回不透明令牌。
    func begin(operation: OperationDescriptor, repository: RepositoryLocation?) -> UInt64 {
        let now = Date()

        let token = queue.withLock { state -> UInt64 in
            let current = state.nextToken
            state.nextToken &+= 1
            state.events.append(.begin(token: current, operation: operation, repository: repository, started: now))
            return current
        }

        scheduleDrain()
        return token
    }

    /// 结束指定令牌对应的活动记录，按结果写入完成、取消或结构化失败日志。
    func finish(token: UInt64, cancelled: Bool, failure: HeadlessPullRequestFailure?) {
        queue.withLock { state in
            state.events.append(.finish(token: token, cancelled: cancelled, failure: failure))
        }

        scheduleDrain()
    }

    /// 在 `@MainActor` 立即冲刷全部已排队事件，保证紧邻同步点即可观察到最新活动条目。
    @MainActor
    func drain() {
        let pending = queue.withLock { state -> [Event] in
            guard !state.events.isEmpty else {
                return []
            }

            let items = state.events
            state.events.removeAll(keepingCapacity: true)
            return items
        }

        for event in pending {
            apply(event)
        }
    }

    /// 调度一次主线程冲刷：当前已在主线程时同步执行，否则异步派发。
    private func scheduleDrain() {
        if Thread.isMainThread {
            MainActor.assumeIsolated {
                drain()
            }
        } else {
            Task { @MainActor [self] in
                drain()
            }
        }
    }

    /// 在 `@MainActor` 执行单条记账事件。
    @MainActor
    private func apply(_ event: Event) {
        switch event {
        case .begin(let token, let operation, let repository, let started):
            let activity = RepositoryActivity(
                kind: .service,
                repository: repository,
                operation: operation,
                started: started
            )

            activities.insert(activity)
            active[token] = activity

        case .finish(let token, let cancelled, let failure):
            guard let activity = active.removeValue(forKey: token) else {
                return
            }

            if cancelled {
                activity.status = .cancelled
            } else if let failure {
                activity.appendNote(.failure(failure.coreFailure), isError: true)
                activity.status = .failed
            } else {
                activity.status = .finished
            }

            activities.finish(activity)
        }
    }
}
