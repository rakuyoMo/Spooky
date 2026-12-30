import Foundation
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyDomain
@testable import SpookyMacAdapters

// MARK: - Session Cancel, Close & Global Failure Resync Tests

extension SigningKeyCreationTests {
    /// 核对 `applySigningKey` 排队期间遇 `session.close()` 或切仓 `session.display(_:)` 时，
    /// 直接返回不可重试的 `.repositoryChanged` 而非误判为可重试的 `.repositoryNotWritable`。
    @Test("applySigningKey 排队遇关窗与切换仓库返回不可重试的 repositoryChanged")
    func applySigningKeyQueuedCloseAndSwitchReturnRepositoryChanged() async throws {
        let root = try FileViewsTests.temporaryDirectory()

        defer {
            try? FileManager.default.removeItem(at: root)
        }

        let repoAURL = root.appending(path: "repo-a")
        let repoBURL = root.appending(path: "repo-b")
        try FileManager.default.createDirectory(at: repoAURL, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: repoBURL, withIntermediateDirectories: true)

        let repoA = RepositoryLocation.local(path: repoAURL.path)
        let repoB = RepositoryLocation.local(path: repoBURL.path)
        let runnerA = try await FileViewsTests.initializeRepository(at: repoA)
        _ = try await FileViewsTests.initializeRepository(at: repoB)

        // 1. 排队中调用 `session.close()`：返回 `.notApplied(reason: .repositoryChanged, canRetry: false)`。
        let closeResult = try await Self.verifyQueuedApplyWithdrawnBySession(
            location: repoA,
            runner: runnerA
        ) { session in
            session.close()
        }

        #expect(closeResult == .notApplied(reason: .repositoryChanged, canRetry: false))
        #expect(try await runnerA.repositorySettings().signingKey == nil)

        // 2. 排队中调用 `session.display(repoB)` 切换仓库：同样返回 `.notApplied(reason: .repositoryChanged, canRetry: false)`。
        let switchResult = try await Self.verifyQueuedApplyWithdrawnBySession(
            location: repoA,
            runner: runnerA
        ) { session in
            session.display(repoB)
        }

        #expect(switchResult == .notApplied(reason: .repositoryChanged, canRetry: false))
        #expect(try await runnerA.repositorySettings().signingKey == nil)
    }

    /// 核对 `applySigningKey` 在排队期（被前序 `ProcessGate` 写阻挡）与运行期（停在 `ProcessGate`）触发 `Task.cancel()` 时，
    /// 真实移除队列等待项与 `.waiting` 活动记录并取消在途 `writeTask`，绝不把 `user.signingkey` 写入 `.git/config`。
    @Test("applySigningKey 在排队期与运行期取消时真实撤回队列并中止在途写盘")
    func applySigningKeyTaskCancellationRemovesQueueEntryAndAbortsInFlightWrite() async throws {
        let root = try FileViewsTests.temporaryDirectory()

        defer {
            try? FileManager.default.removeItem(at: root)
        }

        let repoURL = root.appending(path: "repo")
        let gateDir = root.appending(path: "gates")
        try FileManager.default.createDirectory(at: repoURL, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: gateDir, withIntermediateDirectories: true)

        let blockerGate = try ProcessGate(in: gateDir, name: "blocker")
        let applyGate = try ProcessGate(in: gateDir, name: "apply")

        defer {
            blockerGate.release()
            applyGate.release()
        }

        let location = RepositoryLocation.local(path: repoURL.path)
        let baseRunner = try await FileViewsTests.initializeRepository(at: location)
        let gatedGit = try Self.writeDualGateGitWrapper(
            at: root.appending(path: "dual-gate-git"),
            blockerGate: blockerGate,
            applyGate: applyGate
        )
        let gatedRunner = GitRunner(
            location: location,
            executablePath: gatedGit.path,
            environment: baseRunner.environment
        )

        let session = RepositorySession(
            makeRunner: { _ in gatedRunner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        defer { session.close() }

        session.display(location)
        session.refresh(full: true)
        await session.waitForRefresh()

        let fingerprint = "778899AABBCCDDEEFF00112233445566778899AA"

        // 1. 排队期取消：前序 `ProcessGate` 写占住队列，取消 `applySigningKey` 须立刻清除 `.waiting` 活动且解堵后不写盘。
        try blockerGate.arm()
        let blockerAccepted = session.performGit(
            { runner, _ in
                try await runner.setLocalConfig("spooky.testblocker", to: "held")
            },
            operation: .settings(.write),
            touchesWorkingCopy: false
        )
        #expect(blockerAccepted)
        await blockerGate.arrival()

        let queuedApplyTask = Task {
            await session.applySigningKey(fingerprint, expectedRepository: location)
        }

        await until { session.activities.items.contains { $0.status == .waiting } }
        queuedApplyTask.cancel()
        let queuedResult = await queuedApplyTask.value

        #expect(queuedResult == .notApplied(reason: .repositoryNotWritable, canRetry: true))
        #expect(!session.activities.items.contains { $0.status == .waiting })

        blockerGate.release()
        await until { session.engine.writeQueue.isIdle(location) }
        await session.waitForRefresh()

        #expect(try await baseRunner.repositorySettings().signingKey == nil)

        // 2. 运行期取消：签名写入已在途并停在 `applyGate`，取消 `applySigningKey` 须中止对应 `writeTask` 且不落盘。
        try applyGate.arm()
        let runningApplyTask = Task {
            await session.applySigningKey(fingerprint, expectedRepository: location)
        }

        await applyGate.arrival()
        runningApplyTask.cancel()
        let runningResult = await runningApplyTask.value

        applyGate.release()
        await until { session.engine.writeQueue.isIdle(location) }
        await session.waitForRefresh()

        #expect(runningResult == .notApplied(reason: .repositoryNotWritable, canRetry: true))
        #expect(try await baseRunner.repositorySettings().signingKey == nil)
    }

    /// 核对 `GlobalGitConfigModel.selectCreatedGPGKey` 写第二项失败时：底层回滚磁盘配置，
    /// 模型保留写入错误横幅并重读磁盘刷新 `configuration`，避免内存与磁盘失步。
    @Test("全局签名密钥写失败后回滚磁盘、保留错误横幅并同步最新磁盘配置")
    func globalConfigModelResyncsDiskAndPreservesFailureOnPartialWriteError() async throws {
        let directory = try FileViewsTests.temporaryDirectory()

        defer {
            try? FileManager.default.removeItem(at: directory)
        }

        let newFingerprint = "8899AABBCCDDEEFF00112233445566778899AABB"
        let mockGPG = try Self.writeModernListingGPG(
            at: directory.appending(path: "mock-gpg"),
            fingerprint: newFingerprint
        )

        let configFile = directory.appending(path: "gitconfig")
        try Data(
            """
            [gpg]
            \tprogram = \(mockGPG.path)
            \tformat = ssh
            [user]
            \tname = Original Name
            \tsigningkey = OLD_SSH_KEY
            """.utf8
        )
        .write(to: configFile)

        // 在写入 `gpg.format` 时模拟失败，并顺带更新无关字段 `user.name` 探测失败后是否重读磁盘。
        let failFormatGit = directory.appending(path: "fail-global-format-git")
        let failScript = """
            #!/bin/sh
            set -eu
            for arg in "$@"; do
                if [ "$arg" = "gpg.format" ]; then
                    /usr/bin/git config --global --replace-all -- user.name "Disk Synced Name"
                    printf 'simulated global gpg.format failure\\n' >&2
                    exit 2
                fi
            done
            exec /usr/bin/git "$@"
            """
        try Data(failScript.utf8).write(to: failFormatGit)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: failFormatGit.path)

        let env = ProcessEnvironment.inherit.updating([
            "GIT_CONFIG_GLOBAL": configFile.path,
            "GIT_CONFIG_SYSTEM": "/dev/null",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_PARAMETERS": nil,
            "GIT_CONFIG_COUNT": nil,
        ])
        let baseRunner = GitRunner(location: .local(path: directory.path), environment: env)
        let failingRunner = GitRunner(
            location: .local(path: directory.path),
            executablePath: failFormatGit.path,
            environment: env
        )

        let model = GlobalGitConfigModel(config: GlobalGitConfig(runner: failingRunner), gpgSearchPaths: [])
        await model.reload()

        let baseline = model.captureSigningBaseline()
        let newKey = Self.sampleKey(fingerprint: newFingerprint, signer: "Global User <global@example.invalid>")

        let result = await model.selectCreatedGPGKey(newKey, expectedBaseline: baseline)

        #expect(result == .notApplied(reason: .writeFailed, canRetry: true))
        #expect(model.failure?.operation == .write)
        #expect(model.configuration.signingKey == "OLD_SSH_KEY")
        #expect(model.configuration.signingFormat == .ssh)
        #expect(model.configuration.userName == "Disk Synced Name")

        let disk = try await GlobalGitConfig(runner: baseRunner).read()
        #expect(disk.signingKey == "OLD_SSH_KEY")
        #expect(disk.signingFormat == .ssh)
    }

    /// 核对 `GlobalGitConfigModel` 在非签名键写失败重读对齐磁盘态、在途签名写与失败非签名写交错、
    /// 以及并发非签名写交错时均不以旧盘快照覆写较新配置。
    @Test("全局配置非签名写失败重读对齐磁盘且不被在途签名写或并发非签名写过期覆盖")
    func globalConfigWriteFailureResyncPreventsStaleOverwrite() async throws {
        let fixture = try GlobalConfigResyncTestFixture()
        defer { fixture.cleanup() }

        let model = GlobalGitConfigModel(config: GlobalGitConfig(runner: fixture.runner), gpgSearchPaths: [])
        await model.reload()

        // 1. 单次非签名写失败重读：保留写入错误横幅并同步最新磁盘字段。
        await model.write([(GlobalGitConfiguration.Key.userEmail, "fail-and-sync-name")])

        #expect(model.failure?.operation == .write)
        #expect(model.configuration.userName == "Disk Synced Name")
        #expect(model.configuration.signingKey == "KEY_OLD")
        #expect(model.configuration.signingFormat == .ssh)

        // 2. 在途签名写 W1 + 失败非签名写 W2 交错：W2 不得以 W1 落盘前的旧盘覆写 W1 的新签名配置。
        try await Self.verifyInFlightSigningWriteNotOverwrittenByFailedNonSigningWrite(
            model: model,
            fixture: fixture
        )

        // 3. 非签名写 W1 失败重读期间并发非签名写 W2 成功：W1 迟到的旧盘读结果不得覆写 W2 的新值。
        try await Self.verifyConcurrentNonSigningWriteNotOverwrittenByStaleFailureRead(
            model: model,
            fixture: fixture
        )
    }
}

// MARK: - Session Cancel Helpers

extension SigningKeyCreationTests {
    /// 验证在途签名写 W1（停在落盘前）与失败非签名写 W2 交错后，最终配置保留 W1 的新签名密钥与格式。
    private static func verifyInFlightSigningWriteNotOverwrittenByFailedNonSigningWrite(
        model: GlobalGitConfigModel,
        fixture: GlobalConfigResyncTestFixture
    ) async throws {
        let baselineBeforeW1 = model.captureSigningBaseline()

        try fixture.failGate.arm()
        try fixture.signingGate.arm()
        try fixture.signingReadGate.arm()

        var w2Finished = false

        let w2Task = Task {
            await model.write([(GlobalGitConfiguration.Key.userEmail, "fail-during-signing")])
            w2Finished = true
        }

        await fixture.failGate.arrival()

        let w1Task = Task {
            await model.write([
                (GlobalGitConfiguration.Key.signingKey, "KEY_NEW"),
                (GlobalGitConfiguration.Key.signingFormat, SigningFormat.openpgp.rawValue),
            ])
        }

        await until { model.captureSigningBaseline().writeGeneration > baselineBeforeW1.writeGeneration }

        fixture.failGate.release()
        await fixture.signingGate.arrival()

        var w2EnteredStaleRead = false
        let readWaiter = Task {
            await fixture.signingReadGate.arrival()

            if !Task.isCancelled {
                w2EnteredStaleRead = true
            }
        }

        await until { w2Finished || w2EnteredStaleRead }
        readWaiter.cancel()
        await readWaiter.value

        // 若 W2 未进入读盘（已提前跳过），预放行一次闸门以免 W1 后续 `reload()` 阻塞。
        if !w2EnteredStaleRead {
            fixture.signingReadGate.release()
        }

        fixture.signingGate.release()
        await w1Task.value

        if w2EnteredStaleRead {
            fixture.signingReadGate.release()
        }

        await w2Task.value

        #expect(model.configuration.signingKey == "KEY_NEW")
        #expect(model.configuration.signingFormat == .openpgp)
    }

    /// 验证非签名写 W1 失败重读停在旧盘期间并发非签名写 W2 成功，W1 返回后仍保留 W2 的新值。
    private static func verifyConcurrentNonSigningWriteNotOverwrittenByStaleFailureRead(
        model: GlobalGitConfigModel,
        fixture: GlobalConfigResyncTestFixture
    ) async throws {
        try fixture.concurrentReadGate.arm()

        let w1Task = Task {
            await model.write([(GlobalGitConfiguration.Key.userEmail, "fail-immediate")])
        }

        await fixture.concurrentReadGate.arrival()

        await model.write([(GlobalGitConfiguration.Key.userName, "Concurrent Fresh Name")])
        #expect(model.configuration.userName == "Concurrent Fresh Name")

        fixture.concurrentReadGate.release()
        await w1Task.value

        #expect(model.configuration.userName == "Concurrent Fresh Name")
    }

    /// 先用异步阻塞写入占住队列，再将 `applySigningKey` 排入队列并触发指定会话关闭 / 切仓动作，返回写回结局。
    private static func verifyQueuedApplyWithdrawnBySession(
        location: RepositoryLocation,
        runner: GitRunner,
        withdrawAction: @MainActor (RepositorySession) -> Void
    ) async throws -> CreateGPGKeyDialog.FormState.ApplyResult {
        let session = RepositorySession(
            makeRunner: { _ in runner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        defer { session.close() }

        session.display(location)
        session.refresh(full: true)
        await session.waitForRefresh()

        let started = AsyncSignal()
        let release = AsyncSignal()
        let accepted = session.performGit(
            { _, _ in
                started.signal()
                await release.wait()
            },
            operation: .settings(.write),
            touchesWorkingCopy: false
        )
        #expect(accepted)
        await started.wait()

        let applyTask = Task {
            await session.applySigningKey(
                "AABBCCDDEEFF00112233445566778899AABBCCDD",
                expectedRepository: location
            )
        }

        await until { session.activities.items.contains { $0.status == .waiting } }
        withdrawAction(session)
        let result = await applyTask.value

        release.signal()
        await until { session.engine.writeQueue.isIdle(location) }
        return result
    }

    /// 写入带双闸门的 `git` 包装脚本：分别拦截前序占位写与 `user.signingkey` 写入。
    private static func writeDualGateGitWrapper(
        at url: URL,
        blockerGate: ProcessGate,
        applyGate: ProcessGate
    ) throws -> URL {
        let script = """
            #!/bin/sh
            set -eu
            is_blocker=0
            is_signing_write=0
            for arg in "$@"; do
                if [ "$arg" = "spooky.testblocker" ]; then is_blocker=1; fi
                if [ "$arg" = "user.signingkey" ]; then is_signing_write=1; fi
            done
            if [ "$is_blocker" = "1" ] && \(blockerGate.armed) && \(blockerGate.claim); then
                \(blockerGate.hold)
            fi
            if [ "$is_signing_write" = "1" ] && \(applyGate.armed) && \(applyGate.claim); then
                \(applyGate.hold)
            fi
            exec /usr/bin/git "$@"
            """

        try Data(script.utf8).write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
        return url
    }
}

// MARK: - GlobalConfigResyncTestFixture

/// 隔离验证 `GlobalGitConfigModel` 失败重读与并发写入交错的四闸门测试夹具。
@MainActor
private struct GlobalConfigResyncTestFixture {
    /// 临时根目录。
    let directory: URL

    /// 拦截 `fail-during-signing` 写入以保持其在途占位直到 W1 排队。
    let failGate: ProcessGate

    /// 拦截 W1 写入 `KEY_NEW` 以保持 W1 在途且磁盘仍为旧值。
    let signingGate: ProcessGate

    /// 拦截 W2 在 W1 在途期间发起的旧盘重读。
    let signingReadGate: ProcessGate

    /// 拦截非签名写 W1 失败后的旧盘重读，等待并发非签名写 W2 落盘完成。
    let concurrentReadGate: ProcessGate

    /// 指向隔离全局配置与多闸门 `git` 包装脚本的执行器。
    let runner: GitRunner

    /// 创建隔离全局配置、四道进程闸门与多分支拦截 `git` 脚本。
    init() throws {
        directory = try FileViewsTests.temporaryDirectory()

        let gateDir = directory.appending(path: "gates")
        let snapshotDir = directory.appending(path: "snapshots")
        try FileManager.default.createDirectory(at: gateDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: snapshotDir, withIntermediateDirectories: true)

        failGate = try ProcessGate(in: gateDir, name: "fail")
        signingGate = try ProcessGate(in: gateDir, name: "signing")
        signingReadGate = try ProcessGate(in: gateDir, name: "signing-read")
        concurrentReadGate = try ProcessGate(in: gateDir, name: "concurrent-read")

        let configFile = directory.appending(path: "gitconfig")
        try Data(
            """
            [gpg]
            \tformat = ssh
            [user]
            \tname = Initial Name
            \tsigningkey = KEY_OLD
            """.utf8
        )
        .write(to: configFile)

        let gitScript = try Self.writeGatedGitWrapper(
            at: directory.appending(path: "resync-gated-git"),
            snapshotDir: snapshotDir,
            gates: (failGate, signingGate, signingReadGate, concurrentReadGate)
        )

        runner = GitRunner(
            location: .local(path: directory.path),
            executablePath: gitScript.path,
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": configFile.path,
                "GIT_CONFIG_SYSTEM": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_PARAMETERS": nil,
                "GIT_CONFIG_COUNT": nil,
            ])
        )
    }

    /// 放行所有闸门并清理临时目录。
    func cleanup() {
        failGate.release()
        signingGate.release()
        signingReadGate.release()
        concurrentReadGate.release()
        try? FileManager.default.removeItem(at: directory)
    }
}

extension GlobalConfigResyncTestFixture {
    /// 写入多分支拦截 `git` 包装脚本，分别控制失败占位、在途签名写与旧盘快照重读闸门。
    private static func writeGatedGitWrapper(
        at url: URL,
        snapshotDir: URL,
        gates: (fail: ProcessGate, signing: ProcessGate, signingRead: ProcessGate, concurrentRead: ProcessGate)
    ) throws -> URL {
        let signingSnapshot = GitRunner.shellQuoted(snapshotDir.appending(path: "signing-read.bin").path)
        let concurrentSnapshot = GitRunner.shellQuoted(snapshotDir.appending(path: "concurrent-read.bin").path)

        let script = """
            #!/bin/sh
            set -eu

            is_signing_write=0
            is_fail_during_signing=0
            is_fail_and_sync=0
            is_fail_immediate=0
            is_read=0

            for arg in "$@"; do
                if [ "$arg" = "KEY_NEW" ]; then is_signing_write=1; fi
                if [ "$arg" = "fail-during-signing" ]; then is_fail_during_signing=1; fi
                if [ "$arg" = "fail-and-sync-name" ]; then is_fail_and_sync=1; fi
                if [ "$arg" = "fail-immediate" ]; then is_fail_immediate=1; fi
                if [ "$arg" = "--get-regexp" ]; then is_read=1; fi
            done

            if [ "$is_fail_and_sync" = "1" ]; then
                /usr/bin/git config --global --replace-all -- user.name "Disk Synced Name"
                printf 'simulated non-signing write failure\\n' >&2
                exit 2
            fi

            if [ "$is_fail_during_signing" = "1" ]; then
                if \(gates.fail.armed) && \(gates.fail.claim); then
                    \(gates.fail.hold)
                fi
                printf 'simulated failure during signing write\\n' >&2
                exit 2
            fi

            if [ "$is_fail_immediate" = "1" ]; then
                printf 'simulated immediate non-signing write failure\\n' >&2
                exit 2
            fi

            if [ "$is_signing_write" = "1" ] && \(gates.signing.armed) && \(gates.signing.claim); then
                \(gates.signing.hold)
            fi

            if [ "$is_read" = "1" ]; then
                if \(gates.signingRead.armed) && \(gates.signingRead.claim); then
                    /usr/bin/git "$@" > \(signingSnapshot)
                    \(gates.signingRead.hold)
                    cat \(signingSnapshot)
                    exit 0
                fi

                if \(gates.concurrentRead.armed) && \(gates.concurrentRead.claim); then
                    /usr/bin/git "$@" > \(concurrentSnapshot)
                    \(gates.concurrentRead.hold)
                    cat \(concurrentSnapshot)
                    exit 0
                fi
            fi

            exec /usr/bin/git "$@"
            """

        try Data(script.utf8).write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
        return url
    }
}
