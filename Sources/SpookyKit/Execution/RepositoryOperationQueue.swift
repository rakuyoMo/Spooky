import Foundation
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

    /// 持锁区间结束后使派生执行器上的句柄失效。
    private let active = Mutex(true)

    /// 仅在成功取得写锁后创建。
    init(location: RepositoryLocation) {
        self.location = location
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
    /// 同一服务器同时执行的命令数：经常驻通道执行的命令不另开会话，另开的会话由 ``maximumConnectionSessions`` 限量。
    static let maximumHostCommands = 16

    /// 本机同时执行的命令数。
    static let maximumLocalCommands = 8

    /// 每条连接同时另开的会话数：逐条执行的命令、SFTP 与重新打开常驻通道各占一个；
    /// 加上常驻通道（通道不在时是取消通道）与一个还没释放的会话，不超过 OpenSSH 默认的每条连接 10 个会话（`MaxSessions`）。
    static let maximumConnectionSessions = 8

    /// 同一主机同时打开的取消通道数：被取消的命令在 B 上结束之前一直占着会话，取消得到确认时那个会话也可能还没释放，取消通道只开一条；
    /// 常驻通道在时取消经它发出，不另开会话。
    static let maximumHostCancellations = 1

    /// 主机级并发门闩。
    private var hosts: [String: OperationPermitPool] = [:]

    /// 主机级取消通道门闩。
    private var cancellations: [String: OperationPermitPool] = [:]

    /// 仓库级写操作门闩。
    private var writers: [RepositoryLocation: OperationPermitPool] = [:]

    /// 只读查询可越过写队列；merge-tree 会创建对象，仍按写操作调度。
    nonisolated static func isReadOnly(_ arguments: [String]) -> Bool {
        guard let index = commandIndex(in: arguments) else { return false }

        let command = arguments[index]
        var options = arguments.dropFirst(index + 1)

        if command == "config" {
            // 读全局配置时先写作用域与 --includes，其后的查询与读仓库配置相同。
            if options.starts(with: ["--global", "--includes"]) {
                options = options.dropFirst(2)
            }

            // 读取 .gitmodules 里登记的子模块同样只是查询
            let submodules = options.count == 5
                && options.prefix(4).elementsEqual(["-z", "--file", ".gitmodules", "--get-regexp"])

            // 把布尔值规范成 true 或 false 的按正则读取
            let normalizedBooleans = options.count == 4
                && options.prefix(3).elementsEqual(["-z", "--type=bool-or-str", "--get-regexp"])

            // 合并后的配置与只看仓库本地配置的两种按正则读取
            return submodules
                || normalizedBooleans
                || (options.prefix(2).elementsEqual(["-z", "--get-regexp"]) && options.count == 3)
                || (options.prefix(3).elementsEqual(["-z", "--local", "--get-regexp"]) && options.count == 4)
        }

        // 只读出当前分支名；其余 branch 用法会新建、改名或删除分支。
        if command == "branch" {
            return options.elementsEqual(["--show-current"])
        }

        // 只读出远端地址；其余 remote 子命令会改动远端配置
        if command == "remote" {
            return options.first == "get-url"
        }

        // 只有列出工作树是读取，其余 worktree 子命令都会改动仓库
        if command == "worktree" {
            return options.first == "list"
        }

        // 子模块状态经 submodule--helper 读取，是查询；submodule 的子命令会克隆、检出或改配置，按写操作调度
        if command == "submodule--helper" {
            return options.first == "status"
        }

        // 只有读出 Git LFS 的版本是查询，其余 lfs 子命令会改配置、钩子、.gitattributes 或对象
        if command == "lfs" {
            return options.elementsEqual(["version"])
        }

        // 只计算对象哈希不写入对象库；带 -w 的写入仍走写队列。
        if command == "hash-object" {
            return !options.contains("-w")
        }

        // 只有列出与查看储藏是读取；不带子命令的 stash 等同 push，与其余子命令一样会写入。
        if command == "stash" {
            return options.first.map { ["list", "show"].contains($0) } ?? false
        }

        // 补丁只输出到标准输出时是读取；不带 --stdout 时 Git 会把补丁文件写进工作区等目录
        if command == "format-patch" {
            return options.contains("--stdout")
        }

        return [
            "status", "rev-parse", "rev-list", "merge-base", "check-ref-format",
            "show", "log", "ls-files", "for-each-ref", "diff", "var", "cat-file", "--version",
            "ls-tree", "blame", "shortlog", "archive", "verify-tag", "diff-tree", "ls-remote",
        ]
        .contains(command)
    }

    /// 跳过受支持的全局参数，供调度和认证判断真正的子命令。
    nonisolated static func command(in arguments: [String]) -> String? {
        commandIndex(in: arguments).map { arguments[$0] }
    }

    /// 真正的子命令所在的位置；跳过路径规格开关、`-c <键=值>` 与在子模块里执行的 `-C <路径>`。
    private nonisolated static func commandIndex(in arguments: [String]) -> Int? {
        var index = 0

        // 全局配置与工作目录只改变查询方式，读写属性由真正的子命令决定。
        while index < arguments.count {
            if ["--literal-pathspecs", "--no-literal-pathspecs"].contains(arguments[index]) {
                index += 1
            } else if ["-c", "-C"].contains(arguments[index]), index + 1 < arguments.count {
                index += 2
            } else {
                break
            }
        }

        return index < arguments.count ? index : nil
    }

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

    /// 打开取消通道期间占着主机的一个取消名额，名额用完时按到达顺序等待，任何退出路径都释放名额。
    ///
    /// - Parameters:
    ///   - host: 主机别名。
    ///   - action: 打开取消通道并等它结束的动作。
    func performCancellation<T: Sendable>(
        on host: String,
        action: @Sendable () async throws -> T
    ) async throws -> T {
        let pool = cancellations[host] ?? OperationPermitPool(capacity: Self.maximumHostCancellations)
        cancellations[host] = pool

        return try await pool.withPermit(action)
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
