import Foundation
import SpookyDomain
import Synchronization

// MARK: - OperationPermitPool

/// 可取消的并发门闩；排队中的取消不启动子进程。
actor OperationPermitPool {
    /// 尚可分配的执行槽。
    private var available: Int

    /// 按到达顺序等待的请求。
    private var waiters: [(UUID, CheckedContinuation<Void, Error>)] = []

    /// 创建固定容量的队列。
    init(capacity: Int) {
        available = capacity
    }

    /// 等待执行槽，取消只移除本请求。
    func acquire() async throws {
        try Task.checkCancellation()

        if available > 0 {
            available -= 1
            return
        }

        let id = UUID()
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation {
                waiters.append((id, $0))
            }
        } onCancel: {
            Task { await self.cancel(id) }
        }
    }

    /// 把执行槽交给最早的等待者。
    func release() {
        guard !waiters.isEmpty else {
            available += 1
            return
        }

        waiters.removeFirst().1.resume()
    }

    /// 占着一个执行槽执行 `action`，任何退出路径都释放；排队中被取消时不执行 `action`，抛出 `CancellationError`。
    nonisolated func withPermit<T: Sendable>(_ action: @Sendable () async throws -> T) async throws -> T {
        try await acquire()

        do {
            let result = try await action()
            await release()
            return result
        } catch {
            await release()
            throw error
        }
    }

    /// 只取消仍在队列里的请求；已获得执行槽的请求由执行层回收。
    private func cancel(_ id: UUID) {
        guard let index = waiters.firstIndex(where: { $0.0 == id }) else {
            return
        }

        waiters.remove(at: index).1.resume(throwing: CancellationError())
    }
}

// MARK: - RepositoryWriteHandle

/// 组合写操作已经持有的仓库写锁。事务结束后，同一执行器的后续命令仍须重新排队。
public final class RepositoryWriteHandle: Sendable {
    /// 远端子目录使用体检得出的规范仓库位置。
    let location: RepositoryLocation

    /// 远端写事务对应底层 Rust 会话的事务标识；本机仓库为 `nil`。
    let remoteTransactionID: UInt64?

    /// 持锁区间结束后使派生执行器上的句柄失效。
    private let active = Mutex(true)

    /// 仅在成功取得写锁后创建。
    init(location: RepositoryLocation, remoteTransactionID: UInt64? = nil) {
        self.location = location
        self.remoteTransactionID = remoteTransactionID
    }

    /// 是否仍持有目标仓库的写锁。
    func holds(_ target: RepositoryLocation) -> Bool {
        location == target && active.withLock { $0 }
    }

    /// 释放写锁之前关闭重入权限。
    func finish() {
        active.withLock { $0 = false }
    }
}

// MARK: - RepositoryOperationQueue

/// 同一主机的通道上限与同一工作区的写锁跨执行器共享。
actor RepositoryOperationQueue {
    /// 同一服务器同时执行的远端命令数上限。
    static let maximumHostCommands = 16

    /// 本机同时执行的命令数。
    static let maximumLocalCommands = 8

    /// 主机级并发门闩。
    private var hosts: [String: OperationPermitPool] = [:]

    /// 仓库级写操作门闩。
    private var writers: [RepositoryLocation: OperationPermitPool] = [:]

    /// 取得共享门闩，所有写入路径都必须持有对应仓库的槽。
    func permits(for location: RepositoryLocation) -> (host: OperationPermitPool, write: OperationPermitPool) {
        let (host, capacity): (String, Int) =
            switch location {
            case .remote(let alias, _): (alias, Self.maximumHostCommands)
            case .local: ("", Self.maximumLocalCommands)
            }

        let hostPool = hosts[host] ?? OperationPermitPool(capacity: capacity)
        let writePool = writers[location] ?? OperationPermitPool(capacity: 1)
        hosts[host] = hostPool
        writers[location] = writePool
        return (hostPool, writePool)
    }

    /// 执行期间持有仓库写槽与主机槽，任何退出路径都释放槽位。
    func perform<T: Sendable>(
        at location: RepositoryLocation,
        writing: Bool,
        transaction: RepositoryWriteHandle? = nil,
        action: @Sendable () async throws -> T
    ) async throws -> T {
        let pools = permits(for: location)
        let ownsWrite = writing && transaction?.holds(location) != true

        if ownsWrite { try await pools.write.acquire() }

        do {
            try await pools.host.acquire()
        } catch {
            if ownsWrite { await pools.write.release() }
            throw error
        }

        do {
            try Task.checkCancellation()
            let result = try await action()
            await pools.host.release()
            if ownsWrite { await pools.write.release() }
            return result
        } catch {
            await pools.host.release()
            if ownsWrite { await pools.write.release() }
            throw error
        }
    }
}

// MARK: - GitOperationEvent

/// 一次命令的可观察生命周期，输出片段保留原始字节。
public enum GitOperationEvent: Sendable {
    /// 等待仓库或主机的执行槽。
    case queued

    /// 命令开始执行。
    case started

    /// stdout 或 stderr 的增量内容。
    case output(GitOutputEvent)

    /// 操作完成。
    case completed(GitCommandResult)

    /// 操作失败，错误仍保留类型与原始输出。
    case failed(any Error)

    /// 取消是否已确认远端退出。
    case cancelled(confirmed: Bool)
}

// MARK: - GitOperation

/// 持有命令任务及其事件流；取消传播到本机通道和远端进程组。
public final class GitOperation: Sendable {
    /// 有界事件流按产生顺序交付；完整输出从结果取得。
    public let events: AsyncStream<GitOperationEvent>

    /// 命令执行任务。
    private let task: Task<GitCommandResult, Error>

    /// 等待结果的任务被取消时，同步取消本操作。
    public var value: GitCommandResult {
        get async throws {
            try await withTaskCancellationHandler {
                try await task.value
            } onCancel: {
                self.task.cancel()
            }
        }
    }

    /// 建立命令任务，不把标准输入或连接令牌放入事件。
    init(
        execute: @escaping @Sendable (
            @escaping @Sendable (GitOperationEvent) -> Void
        ) async throws -> GitCommandResult
    ) {
        let (events, continuation) = AsyncStream<GitOperationEvent>.makeStream(bufferingPolicy: .bufferingNewest(256))
        self.events = events
        task = Task {
            defer { continuation.finish() }
            continuation.yield(.queued)

            do {
                let result = try await execute { continuation.yield($0) }
                continuation.yield(.completed(result))
                return result
            } catch {
                if error is CancellationError || ((error as? GitError)?.isCancelled ?? false) {
                    continuation.yield(.cancelled(confirmed: true))
                } else if (error as? RemoteConnectionError)?.kind == .cancellationUnconfirmed {
                    continuation.yield(.cancelled(confirmed: false))
                } else {
                    continuation.yield(.failed(error))
                }

                throw error
            }
        }
    }

    /// 用户取消与过期读取共用这一入口。
    public func cancel() {
        task.cancel()
    }
}
