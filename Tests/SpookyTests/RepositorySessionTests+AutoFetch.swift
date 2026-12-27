import Foundation
import SpookyDomain
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

/// 自动获取的调度：逐个远端判断是否到期，跨重启保留的获取时刻，跳过的远端、让路与暂停、重新计时。
extension RepositorySessionTests {
    /// 远端 origin 与 second 的地址带主机，经测试用的 ssh 在本机取；nearby 是本机路径，file 是 `file://`，自动获取都跳过。
    /// 每个到期的远端各记一条记录，second 失败只记进 Activity；手动获取、失败的获取同样更新时刻，重建调度后仍按保存的时刻判断；
    /// 获取中途有用户发起的写操作时停下让路。
    @Test("自动获取：逐远端到期、记录、跳过的远端、让路与保存的时刻")
    func autoFetch() async throws {
        let directory = try temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let gate = try ProcessGate(in: directory)
        let (runner, other) = try await makeSyncRepository(in: directory)
        try await useHostAddresses(runner, in: directory, gate: gate)

        let session = try await openSession(runner)
        defer { session.close() }

        var failures: [CoreFailure] = []
        session.onFailure = { failures.append($0) }

        let defaults = MemoryDefaults()
        let persistence = UserDefaultsPersistence(defaults: defaults)
        let settings = EngineSettingsStore(persistence: persistence)
        settings.setAutoFetchInterval(300)

        // 从整秒开始：保存的时刻按 Unix 秒存取，整秒读回来与原值相等
        let conditions = AutoFetchConditions(now: Date(timeIntervalSince1970: Date().timeIntervalSince1970.rounded()))
        let scheduler = conditions.scheduler(for: session, settings: settings)

        try await firstChecks(scheduler, conditions: conditions, session: session, other: other, settings: settings)
        #expect(failures.isEmpty)

        try await perRemoteTimes(scheduler, conditions: conditions, session: session, settings: settings)
        try await skippedChecks(conditions: conditions, session: session, runner: runner, settings: settings)
        try await yielding(scheduler, conditions: conditions, session: session, gate: gate, settings: settings)
        try await enterRepositoryFetch(scheduler, conditions: conditions, session: session, runner: runner, settings: settings)
        await rescheduling(scheduler, conditions: conditions, session: session, settings: settings)
    }
}

// MARK: - Auto Fetch Steps

extension RepositorySessionTests {
    /// 重新计时后 10 s 检查；窗口不显示仓库时不获取，下一次检查排在 160 s 后；
    /// 显示仓库后两个带主机的远端都从没获取过，各自获取、各记一条，本机路径与 `file://` 不获取也不记时刻。
    private func firstChecks(
        _ scheduler: RepositoryAutoFetch,
        conditions: AutoFetchConditions,
        session: RepositorySession,
        other: GitRunner,
        settings: EngineSettingsStore
    ) async throws {
        let persistence = settings.persistence
        let runner = try #require(session.runner)
        let first = conditions.now.addingTimeInterval(RepositoryAutoFetch.initialDelay)

        scheduler.restart()
        #expect(scheduler.nextCheck == first)

        await expectCheck(scheduler, now: first, fetches: [], session: session, persistence: persistence)
        #expect(scheduler.nextCheck == first.addingTimeInterval(RepositoryAutoFetch.checkInterval))

        // 显示仓库后获取：origin 带来新提交，second 指向不存在的仓库
        conditions.showsRepository = true
        let pushed = try await commitAndPush(other, message: "remote")

        // 后面等获取时刻的步骤以这两次获取为前提，没开始时立即结束，不空等
        let both = ["origin", "second"]
        try #require(await expectCheck(scheduler, now: first, fetches: both, session: session, persistence: persistence))
        #expect(try await tracking(runner) == pushed)

        let records = Array(remoteRecords(runner, in: session.activities).prefix(2))
        let title = AppLocalization.text("sync.autoFetch")

        #expect(records.map(\.target) == [.fetch("second"), .fetch("origin")])
        #expect(records.map(\.status) == [.failed, .finished])
        #expect(records.allSatisfy { $0.title == title })

        // 获取时刻在主线程上补记
        let repository = runner.location
        await until { RemoteFetchTimes.lastFetch(of: "second", in: repository, persistence: persistence) != nil }

        #expect(RemoteFetchTimes.lastFetch(of: "origin", in: repository, persistence: persistence) != nil)
        #expect(RemoteFetchTimes.lastFetch(of: "nearby", in: repository, persistence: persistence) == nil)
        #expect(RemoteFetchTimes.lastFetch(of: "file", in: repository, persistence: persistence) == nil)
    }

    /// 间隔未到不获取；只有 origin 到期时只取 origin，刚取过的 second 不挡它；
    /// 手动获取 second 失败也更新它的时刻；重建调度对象后照保存的时刻判断。
    private func perRemoteTimes(
        _ scheduler: RepositoryAutoFetch,
        conditions: AutoFetchConditions,
        session: RepositorySession,
        settings: EngineSettingsStore
    ) async throws {
        let persistence = settings.persistence
        let repository = try #require(session.repository)
        let old = conditions.now.addingTimeInterval(-1000)
        let later = conditions.now.addingTimeInterval(100)

        await expectCheck(scheduler, now: later, fetches: [], session: session, persistence: persistence)

        // 只让 origin 到期；后面要等它的新时刻，这次获取没开始时立即结束
        seedFetchTime("origin", in: repository, at: old, persistence: persistence)
        try #require(await expectCheck(scheduler, now: later, fetches: ["origin"], session: session, persistence: persistence))

        // 手动获取失败同样更新时刻
        let before = RemoteFetchTimes.lastFetch(of: "second", in: repository, persistence: persistence)
        session.quickFetch(remote: "second", persistence: persistence)
        await session.writeTask?.value

        await until { RemoteFetchTimes.lastFetch(of: "second", in: repository, persistence: persistence) != before }

        // 模拟重启：新的调度对象读到保存的时刻，origin 刚取过、不到期
        let reopened = conditions.scheduler(for: session, settings: settings)

        await until { RemoteFetchTimes.lastFetch(of: "origin", in: repository, persistence: persistence) ?? old > old }
        await expectCheck(reopened, now: later, fetches: [], session: session, persistence: persistence)
    }

    /// origin 设了 skipFetchAll、系统网络路径不可用或另有写操作时都不获取，跳过不更新它的时刻。
    private func skippedChecks(
        conditions: AutoFetchConditions,
        session: RepositorySession,
        runner: GitRunner,
        settings: EngineSettingsStore
    ) async throws {
        let persistence = settings.persistence
        let repository = runner.location
        let old = conditions.now.addingTimeInterval(-1000)
        let later = conditions.now.addingTimeInterval(100)
        let scheduler = conditions.scheduler(for: session, settings: settings)

        seedFetchTime("origin", in: repository, at: old, persistence: persistence)

        _ = try await runner.run(["config", "--local", "remote.origin.skipFetchAll", "true"])
        await expectCheck(scheduler, now: later, fetches: [], session: session, persistence: persistence)

        _ = try await runner.run(["config", "--local", "--unset", "remote.origin.skipFetchAll"])
        conditions.networkAvailable = false
        await expectCheck(scheduler, now: later, fetches: [], session: session, persistence: persistence)
        #expect(RemoteFetchTimes.lastFetch(of: "origin", in: repository, persistence: persistence) == old)

        // 另有写操作时不获取
        conditions.networkAvailable = true
        session.quickFetch(remote: "second", persistence: persistence)

        await expectCheck(scheduler, now: later, fetches: [], session: session, persistence: persistence)
        await session.writeTask?.value
    }

    /// origin 与 second 都到期，origin 获取到一半时手动获取 nearby：自动获取停下让路，记录写明让给了哪个操作、记为取消，
    /// 这次检查里 second 不再获取；origin 的时刻保留开始获取时记下的值，手动获取随后照常完成。
    private func yielding(
        _ scheduler: RepositoryAutoFetch,
        conditions: AutoFetchConditions,
        session: RepositorySession,
        gate: ProcessGate,
        settings: EngineSettingsStore
    ) async throws {
        let persistence = settings.persistence
        let runner = try #require(session.runner)
        let repository = runner.location
        let old = conditions.now.addingTimeInterval(-1000)
        let later = conditions.now.addingTimeInterval(100)

        seedFetchTime("origin", in: repository, at: old, persistence: persistence)
        seedFetchTime("second", in: repository, at: old, persistence: persistence)

        // origin 的获取停在测试用的 ssh 里，开始时记下的时刻在主线程上补记
        try gate.arm()
        defer { gate.release() }

        let checking = Task { await scheduler.check(now: later) }
        await gate.arrival()
        await until { RemoteFetchTimes.lastFetch(of: "origin", in: repository, persistence: persistence) != old }

        let started = RemoteFetchTimes.lastFetch(of: "origin", in: repository, persistence: persistence)
        session.quickFetch(remote: "nearby", persistence: persistence)

        #expect(await checking.value == ["origin"])
        await until { session.engine.writeQueue.isIdle(repository) }

        // 新的在前：手动获取 nearby 完成，origin 的自动获取写明让给了它
        let records = Array(remoteRecords(runner, in: session.activities).prefix(2))
        let quickFetch = AppLocalization.text("sync.quickFetch")

        #expect(records.map(\.target) == [.fetch("nearby"), .fetch("origin")])
        #expect(records.map(\.status) == [.finished, .cancelled])
        #expect(records.last?.log.contains(AppLocalization.text("sync.autoFetch.yielded", quickFetch)) ?? false)

        #expect(RemoteFetchTimes.lastFetch(of: "origin", in: repository, persistence: persistence) == started)
        #expect(RemoteFetchTimes.lastFetch(of: "second", in: repository, persistence: persistence) == old)
    }

    /// 每次进入仓库视图的获取：默认打开、忽略上次获取时间且不受周期 Never 限制；
    /// 仓库还没读出远端时保留待执行状态，读出后立即获取；关闭开关后回到仅按间隔判断。
    private func enterRepositoryFetch(
        _ scheduler: RepositoryAutoFetch,
        conditions: AutoFetchConditions,
        session: RepositorySession,
        runner: GitRunner,
        settings: EngineSettingsStore
    ) async throws {
        let persistence = settings.persistence
        let repository = runner.location
        let now = conditions.now

        // 两个远端刚获取过，正常周期检查不触发
        seedFetchTime("origin", in: repository, at: now, persistence: persistence)
        seedFetchTime("second", in: repository, at: now, persistence: persistence)

        #expect(scheduler.fetchesOnEnter)

        // 周期设为 Never 时，进入仓库视图仍立即获取全部符合条件的远端，结束后不排下一次周期检查
        settings.setAutoFetchInterval(0)
        scheduler.entered()

        #expect(scheduler.isPendingEnterFetch)
        #expect(scheduler.nextCheck == now)

        try #require(await expectCheck(
            scheduler,
            now: now,
            fetches: ["origin", "second"],
            session: session,
            persistence: persistence
        ))
        #expect(!scheduler.isPendingEnterFetch)
        #expect(scheduler.nextCheck == nil)

        // 仓库还没读出快照时，进入获取保留待执行状态，不提前放弃
        let unloaded = RepositorySession(
            makeRunner: { _ in runner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        unloaded.display(repository)
        defer { unloaded.close() }

        let waiting = conditions.scheduler(for: unloaded, settings: settings)
        waiting.start()
        defer { waiting.stop() }

        waiting.entered()
        #expect(await waiting.check(now: now).isEmpty)
        #expect(waiting.isPendingEnterFetch)
        #expect(waiting.nextCheck == now)

        // 仓库就绪前关闭开关，即使周期保持 Never，这次进入获取也会立即取消
        settings.setFetchesOnEnter(false)
        #expect(!waiting.isPendingEnterFetch)
        #expect(waiting.nextCheck == nil)

        // 会话的 display 只切换仓库位置，窗口会另行启动首次刷新
        unloaded.refresh()
        await unloaded.waitForRefresh()
        await untilFinished { unloaded.history.activeTasks }
        try #require(unloaded.canFetch)
        #expect(await waiting.check(now: now).isEmpty)

        // 关闭 “进入时获取” 后，进入仓库视图只按周期重新计时，不忽略上次获取时刻
        settings.setAutoFetchInterval(300)
        #expect(!scheduler.fetchesOnEnter)

        scheduler.entered()
        #expect(!scheduler.isPendingEnterFetch)
        #expect(scheduler.nextCheck == now.addingTimeInterval(RepositoryAutoFetch.initialDelay))

        await expectCheck(scheduler, now: now.addingTimeInterval(10), fetches: [], session: session, persistence: persistence)

        // 恢复默认开关，后续步骤继续在开启状态下测试重新计时
        persistence.removeObject(forKey: RepositoryAutoFetch.fetchOnEnterKey)
        settings.reload()
    }

    /// 暂停后不排检查，重新计时排在 10 s 后；开始计时后改了间隔重新计时，改成 Never 停止。
    private func rescheduling(
        _ scheduler: RepositoryAutoFetch,
        conditions: AutoFetchConditions,
        session: RepositorySession,
        settings: EngineSettingsStore
    ) async {
        let persistence = settings.persistence

        scheduler.pause()
        #expect(scheduler.nextCheck == nil)

        scheduler.restart()
        #expect(scheduler.nextCheck == conditions.now.addingTimeInterval(RepositoryAutoFetch.initialDelay))

        // 时钟不动时周期检查不会到期，只看偏好变化后的重新计时
        scheduler.start()
        defer { scheduler.stop() }

        conditions.now = conditions.now.addingTimeInterval(5)
        settings.setAutoFetchInterval(600)

        let expected = conditions.now.addingTimeInterval(RepositoryAutoFetch.initialDelay)
        await until { scheduler.nextCheck == expected }

        settings.setAutoFetchInterval(0)
        await until { scheduler.nextCheck == nil }

        await expectCheck(scheduler, now: expected, fetches: [], session: session, persistence: persistence)
        #expect(scheduler.nextCheck == nil)
    }

    /// 检查一次并核对这次获取的远端；不符时的记录带上实际获取的远端，以及决定获取哪些远端的状态：
    /// 仓库能否获取、会话读到的远端、各远端距上次获取的秒数。
    ///
    /// - Parameters:
    ///   - scheduler: 调度对象。
    ///   - now: 这次检查的时刻。
    ///   - expected: 应当获取的远端。
    ///   - session: 调度对象所属的会话。
    ///   - persistence: 保存获取时刻的持久化端口。
    ///   - sourceLocation: 记录指向的调用位置。
    /// - Returns: 获取的远端是否与预期相符。
    @discardableResult
    private func expectCheck(
        _ scheduler: RepositoryAutoFetch,
        now: Date,
        fetches expected: [String],
        session: RepositorySession,
        persistence: any PersistencePort,
        sourceLocation: SourceLocation = #_sourceLocation
    ) async -> Bool {
        // 状态在检查之前取：检查会改写获取时刻
        let remotes = session.history.snapshot?.remotes.map(\.name)

        let times = (remotes ?? []).map { remote in
            let last = session.repository.flatMap {
                RemoteFetchTimes.lastFetch(of: remote, in: $0, persistence: persistence)
            }
            return "\(remote)=\(last.map { String(now.timeIntervalSince($0)) } ?? "nil")"
        }

        let state = "canFetch=\(session.canFetch) isWriting=\(session.isWriting) "
            + "remotes=\(remotes.map(String.init(describing:)) ?? "nil") secondsSinceFetch=\(times)"

        let fetched = await scheduler.check(now: now)

        #expect(fetched == expected, "\(state)", sourceLocation: sourceLocation)
        return fetched == expected
    }

    /// origin 与 second 改用带主机的地址，经测试用的 ssh 在本机执行服务端命令；另加本机路径与 `file://` 两个远端。
    ///
    /// - Parameters:
    ///   - runner: 本地仓库的执行器。
    ///   - directory: 放远端仓库与测试用 ssh 的目录。
    ///   - gate: 武装后，第一次经测试用的 ssh 连接认领武装并停在闸门上。
    private func useHostAddresses(_ runner: GitRunner, in directory: URL, gate: ProcessGate) async throws {
        let bare = directory.appending(path: "remote.git").path
        let ssh = directory.appending(path: "fake-ssh")

        // 最后一个参数是 “git-upload-pack '<路径>'”，换成 git 子命令在本机执行
        let source = """
            #!/bin/sh
            for last; do :; done
            if \(gate.claim); then
                \(gate.hold)
            fi
            exec sh -c "git ${last#git-}"

            """

        try Data(source.utf8).write(to: ssh)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: ssh.path)

        _ = try await runner.run(["config", "--local", "core.sshCommand", ssh.path])
        _ = try await runner.run(["config", "--local", "ssh.variant", "simple"])
        _ = try await runner.run(["remote", "set-url", "origin", "ssh://example.invalid" + bare])
        _ = try await runner.run([
            "remote", "add", "second", "ssh://example.invalid" + directory.appending(path: "missing.git").path,
        ])
        _ = try await runner.run(["remote", "add", "nearby", bare])
        _ = try await runner.run(["remote", "add", "file", "file://" + bare])
    }

    /// 在测试持久化存储中直接写入指定远端的上次获取时刻，用于构造回拨过期夹具而不受生产单调递增约束限制。
    private func seedFetchTime(
        _ remote: String,
        in repository: RepositoryLocation,
        at date: Date,
        persistence: any PersistencePort
    ) {
        var table = persistence.nestedDoubleDictionary(forKey: RemoteFetchTimes.key) ?? [:]
        var repoTimes = table[repository.displayPath] ?? [:]
        repoTimes[remote] = date.timeIntervalSince1970
        table[repository.displayPath] = repoTimes
        persistence.set(table, forKey: RemoteFetchTimes.key)
    }
}

// MARK: - AutoFetchConditions

/// 测试里控制自动获取调度看到的时刻、窗口与网络。
@MainActor
private final class AutoFetchConditions {
    /// 调度读到的当前时刻。
    var now: Date

    /// 窗口是否正显示仓库且没有挂 sheet。
    var showsRepository = false

    /// 系统网络路径是否可用。
    var networkAvailable = true

    /// 从这个时刻开始。
    init(now: Date) {
        self.now = now
    }

    /// 建立读这些条件的调度对象。
    func scheduler(for session: RepositorySession, settings: EngineSettingsStore) -> RepositoryAutoFetch {
        RepositoryAutoFetch(
            session: session,
            settings: settings,
            clock: { [weak self] in self?.now ?? .distantPast },
            isNetworkAvailable: { [weak self] in self?.networkAvailable ?? false },
            showsRepository: { [weak self] in self?.showsRepository ?? false }
        )
    }
}
