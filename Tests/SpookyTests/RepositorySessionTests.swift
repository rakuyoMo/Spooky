import Foundation
import SpookyDomain
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - RepositorySessionTests

/// 会话的刷新生命周期、写操作与视图状态：以受控响应验证旧数据保留和过期请求隔离。
@MainActor
struct RepositorySessionTests {
    /// 同一受控测试中依次验证刷新保留与失败恢复、切换关闭丢弃过期响应，以及写操作取消与退出清理。
    @Test("刷新保留、过期响应隔离与写操作取消退出")
    func lifecycleAndCancellation() async throws {
        try await verifyRefreshAndRecovery()
        try await verifyObsoleteResponses()
        try await verifyCancelAndShutdown()
    }
}

// MARK: - Steps

extension RepositorySessionTests {
    /// 刷新中和失败后都保留快照，恢复成功后替换状态并保留仍存在的选区；刷新中再次请求不重复读取，完整刷新留到本次结束后补做。
    private func verifyRefreshAndRecovery() async throws {
        let source = ControlledStatusSource()
        var calls = source.calls.makeAsyncIterator()
        let session = RepositorySession(
            loadStatus: { _ in try await source.read() },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        session.display(RepositoryLocation.local(path: "/temporary/repository"))

        let first = try snapshot("first.txt")
        session.refresh()
        _ = await calls.next()

        #expect(session.isRefreshing)

        await source.complete(.success(first))
        await session.refreshTask?.value
        session.selectedID = StatusRowID(path: "first.txt", kind: .untracked)

        #expect(session.status == first)

        // 失败时保留旧快照；刷新中再次请求不会发起第二条相同读取
        session.refresh()
        _ = await calls.next()
        let failingTask = session.refreshTask

        #expect(session.status == first)
        #expect(session.isRefreshing)

        session.refresh()
        #expect(await source.pendingCount == 1)

        await source.complete(.failure(StatusParseError(record: "broken record")))
        await failingTask?.value
        #expect(session.status == first)
        #expect(session.failure.map(FailureLocalizer.localize)?.details == "broken record")
        #expect(!session.isRefreshing)

        // 恢复成功后清除错误，仍存在的文件继续选中
        session.refresh()
        _ = await calls.next()
        await source.complete(.success(first))
        await session.refreshTask?.value

        #expect(session.failure == nil)
        #expect(session.selectedID?.path == "first.txt")

        // 选中的文件不在新状态里时取消选择
        let second = try snapshot("second.txt")
        session.refresh()
        _ = await calls.next()
        await source.complete(.success(second))
        await session.refreshTask?.value

        #expect(session.status == second)
        #expect(session.selectedID == nil)

        // 刷新中收到的完整刷新不会被合并丢弃，本次结束后自动再读一次
        session.refresh()
        _ = await calls.next()
        session.refresh(full: true)

        #expect(await source.pendingCount == 1)

        await source.complete(.success(first))
        _ = await calls.next()
        await source.complete(.success(second))
        await session.refreshTask?.value

        #expect(session.status == second)
        #expect(!session.isRefreshing)
    }

    /// 切换仓库后，忽略取消的读取即使晚到也不能覆盖新结果；关闭仓库后迟到的结果同样丢弃。
    private func verifyObsoleteResponses() async throws {
        let source = ControlledStatusSource()
        var calls = source.calls.makeAsyncIterator()
        let session = RepositorySession(
            loadStatus: { _ in try await source.read() },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )

        session.display(RepositoryLocation.local(path: "/temporary/first"))
        session.refresh()
        _ = await calls.next()

        let obsoleteTask = session.refreshTask

        // 切到第二个仓库后，第一个仓库的读取晚到也不写回
        session.display(RepositoryLocation.local(path: "/temporary/second"))
        session.refresh()
        _ = await calls.next()
        await source.complete(.success(try snapshot("obsolete.txt")))
        await obsoleteTask?.value

        #expect(session.repository?.path == "/temporary/second")
        #expect(session.status == nil)
        #expect(session.isRefreshing)

        await source.complete(.success(try snapshot("current.txt")))
        await session.refreshTask?.value

        #expect(session.status?.entries.first?.path == "current.txt")

        // 关闭仓库时进行中的读取晚到也不写回
        session.refresh()
        _ = await calls.next()

        let closingTask = session.refreshTask
        session.selectedRecentLocation = .local(path: "/temporary/second")
        session.close()

        await source.complete(.success(try snapshot("late.txt")))
        await closingTask?.value

        #expect(session.repository == nil)
        #expect(session.status == nil)
        #expect(session.selectedRecentLocation == nil)
        #expect(!session.isRefreshing)
    }

    /// 用户取消后仓库回到空闲，记录保留取消状态并允许重新刷新；退出时取消并等待写入结束，仓库随之空闲，不遗留后台任务。
    private func verifyCancelAndShutdown() async throws {
        let status = try snapshot("file")
        let session = RepositorySession(
            loadStatus: { _ in status },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        let location = RepositoryLocation.local(path: "/temporary/cancel-" + UUID().uuidString)

        session.display(location)
        defer { session.close() }

        // 取消：写操作开始后由用户取消
        let (gate, release) = AsyncStream<Void>.makeStream()
        defer { release.finish() }

        await startBlockingWrite(in: session, gate: gate)
        #expect(session.isWriting)

        let task = try #require(session.writeTask)
        task.cancel()
        await task.value
        await session.refreshTask?.value

        #expect(!session.isWriting)
        #expect(session.canWrite)
        #expect(session.failure == nil)

        // 写入结束后的完整刷新另记读取，按标题找到写操作的记录
        let activity = try #require(session.activities.items.first { $0.title == "Fetch" })
        #expect(activity.status == .cancelled)
        #expect(activity.log.contains("transferring"))
        #expect(activity.cancel == nil)

        // 退出：进行中的写操作被取消，等它结束后才返回
        let (closing, finish) = AsyncStream<Void>.makeStream()
        defer { finish.finish() }

        await startBlockingWrite(in: session, gate: closing)
        await session.shutdown()

        #expect(session.repository == nil && session.writeTask == nil)
        #expect(session.engine.writeQueue.isIdle(location))
        #expect(session.activities.items.first { $0.title == "Fetch" }?.status == .cancelled)
    }
}

// MARK: - Helpers

extension RepositorySessionTests {
    /// 开始写操作 “Fetch”：先输出一行，再一直等闸门，闸门不放行时直到被取消才结束；等它真正开始后返回。
    ///
    /// - Parameters:
    ///   - session: 执行写操作的会话。
    ///   - gate: 写操作等待的闸门。
    private func startBlockingWrite(in session: RepositorySession, gate: AsyncStream<Void>) async {
        let (started, signal) = AsyncStream<Void>.makeStream()

        session.performGit(
            { _, output in
                output.receive(.standardError(Data("transferring\n".utf8)))
                signal.finish()

                for await _ in gate { }
            },
            operation: .custom("Fetch")
        )

        for await _ in started { }
    }
}

/// 测试快照经生产解析器生成，避免镜像实现中的状态构造逻辑。
private func snapshot(_ path: String) throws -> WorkingCopyStatus {
    try WorkingCopyStatus(porcelainV2: Data(
        "# branch.oid (initial)\0# branch.head main\0? \(path)\0".utf8
    ))
}

// MARK: - ControlledStatusSource

/// 由测试决定读取完成顺序，故意允许已取消任务继续收到响应。
private actor ControlledStatusSource {
    /// 每条读取开始后发出通知。
    let calls: AsyncStream<Void>

    /// 请求通知的写入端。
    private let continuation: AsyncStream<Void>.Continuation

    /// 等待响应的读取。
    private var pending: [CheckedContinuation<WorkingCopyStatus, Error>] = []

    /// 等待中的命令数量。
    var pendingCount: Int { pending.count }

    /// 创建测试专用的异步通知通道。
    init() {
        (calls, continuation) = AsyncStream<Void>.makeStream()
    }

    /// 挂起直到测试交付结果。
    func read() async throws -> WorkingCopyStatus {
        try await withCheckedThrowingContinuation {
            pending.append($0)
            continuation.yield(())
        }
    }

    /// 完成最早的读取请求。
    func complete(_ result: Result<WorkingCopyStatus, Error>) {
        pending.removeFirst().resume(with: result)
    }
}
