import Foundation
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyDomain
@testable import SpookyMacAdapters

// MARK: - GlobalGitConfigModel Concurrent Reload & Write Tests

extension SigningKeyCreationTests {
    /// 核对 `GlobalGitConfigModel` 在写后 `reload` 与并发写入（成功 / 失败）以及 `reload()` 与 `write`
    /// （含延迟读失败）交错时，迟到的读盘结果既不覆写较新配置也不抹除或覆盖 `failure`。
    @Test("全局配置写后重载与并发读写交错时不以旧快照或过期读错覆写新状态")
    func globalConfigConcurrentWriteAndReloadPreventStaleOverwrite() async throws {
        let fixture = try GlobalConfigReloadRaceFixture()
        defer { fixture.cleanup() }

        let model = GlobalGitConfigModel(config: GlobalGitConfig(runner: fixture.runner), gpgSearchPaths: [])
        await model.reload()
        #expect(model.configuration.userName == "Initial Name")
        #expect(model.failure == nil)

        // 1. 并发 `write` W1（写后 `reload` 停在读闸门）+ `write` W2（写成功并完成 `reload`）：
        //    放行 W1 的迟到 `reload` 后，内存配置仍保持 W2 的最新值。
        try fixture.staleReadGate.arm()
        let w1SuccessTask = Task {
            await model.write([(GlobalGitConfiguration.Key.userName, "W1 Stale Name")])
        }
        await fixture.staleReadGate.arrival()

        await model.write([(GlobalGitConfiguration.Key.userName, "W2 Fresh Name")])
        #expect(model.configuration.userName == "W2 Fresh Name")
        #expect(model.failure == nil)

        fixture.staleReadGate.release()
        await w1SuccessTask.value

        #expect(model.configuration.userName == "W2 Fresh Name")
        #expect(model.failure == nil)

        // 2. W1 处于写后 `reload` 阶段 + W2 写失败并留有磁盘同步值：
        //    W1 已释放写计数，W2 正常重读对齐磁盘；放行 W1 后仍保留 W2 的 `.write` 错误横幅与新配置。
        try fixture.staleReadGate.arm()
        let w1FailRaceTask = Task {
            await model.write([(GlobalGitConfiguration.Key.userName, "W1 Before Failure")])
        }
        await fixture.staleReadGate.arrival()

        await model.write([(GlobalGitConfiguration.Key.userEmail, "fail-and-sync-name")])

        fixture.staleReadGate.release()
        await w1FailRaceTask.value

        #expect(model.failure?.operation == .write)
        #expect(model.configuration.userName == "W2 Disk Synced Name")

        // 3. `reload()` 与 `write` 并发（含迟到旧快照与迟到读失败）：
        //    迟到读盘不得覆盖 `write` 写入的新配置，也不得用过期读错误覆写已清空的 `failure`。
        try await Self.verifyConcurrentReloadAndWriteGuards(model: model, fixture: fixture)
    }

    /// 核对在途非签名写期间 `selectCreatedGPGKey` 发起的旧盘读取（成功冲突或延迟读失败）在写结束后自动失效，
    /// 既不回退新写入字段也不将 `.write` 错误覆写为 `.read`，且乱序签名写失败归零后仍正常重读磁盘。
    @Test("在途非签名写使选钥旧读盘失效且乱序签名写失败仍重读磁盘")
    func globalConfigInFlightWriteInvalidatesSelectReadAndOutOfOrderFailureResyncs() async throws {
        let fixture = try GlobalConfigReloadRaceFixture()
        defer { fixture.cleanup() }

        let model = GlobalGitConfigModel(config: GlobalGitConfig(runner: fixture.runner), gpgSearchPaths: [])
        await model.reload()
        #expect(model.configuration.userName == "Initial Name")
        #expect(model.configuration.signingKey == "KEY_A")

        let newKey = Self.sampleKey(
            fingerprint: "AABBCCDDEEFF00112233445566778899AABBCCDD",
            signer: "Reload Guard <guard@example.invalid>"
        )

        // 1. 非签名写 W 在途期间 `selectCreatedGPGKey` 读到旧盘与外部签名变更：
        //    W 写盘完成后旧读盘返回不得将 `userName` 回退为旧值，也不得导致 W 的写后重读失效。
        try await Self.verifySelectCreatedKeyStaleReadCannotRevertConcurrentWrite(
            model: model,
            fixture: fixture,
            newKey: newKey
        )

        // 2. 非签名失败写 W 在途期间 `selectCreatedGPGKey` 发起延迟失败读盘：
        //    W 写入失败并进入失败重读后，旧读盘失败返回不得将 `.write` 覆写为 `.read`。
        try await Self.verifySelectCreatedKeyDelayedReadErrorCannotOverwriteWriteFailure(
            model: model,
            fixture: fixture,
            newKey: newKey
        )

        // 3. 签名写 W1 在途期间排队签名写 W2 取消抬高代次：
        //    W1 随后写失败且在途写归零时，仍应重读磁盘对齐最新字段，不得被旧代次永久拦截。
        try await Self.verifyOutOfOrderSigningWriteFailureStillReloadsDisk(
            model: model,
            fixture: fixture
        )
    }

    /// 核对前序成功写的写后重读被在途写跳过、且后续排队写被取消归零时，
    /// 内存配置仍自动补刷到前序落盘新值，而无前序成功写的单次取消不触发无谓读盘。
    @Test("前序成功写后的取消归零触发兜底补刷且单次取消不触发无谓读盘")
    func globalConfigCancelledWriteTriggersPendingIdleReloadOnlyWhenNeeded() async throws {
        let fixture = try GlobalConfigReloadRaceFixture()
        defer { fixture.cleanup() }

        let model = GlobalGitConfigModel(config: GlobalGitConfig(runner: fixture.runner), gpgSearchPaths: [])
        await model.reload()
        #expect(model.configuration.userName == "Initial Name")

        // 1. 无前序被跳过的成功写时，单次取消写入不得触发额外读盘。
        let readCountBeforeSingleCancel = fixture.readCount()
        let singleCancelTask = try await fixture.gateWrite(model, ConfigKey.userName, "Never Written")

        singleCancelTask.cancel()
        await singleCancelTask.value
        await untilFinished { [model.idleReloadTask].compactMap { $0 } }

        #expect(model.idleReloadTask == nil)
        #expect(fixture.readCount() == readCountBeforeSingleCancel)
        #expect(model.configuration.userName == "Initial Name")
        #expect(model.failure == nil)

        // 2. W1 写成功时因 W2 在途跳过写后 `reload()`，随后 W2 被取消使在途写归零：
        //    内存配置须自动刷新为 W1 落盘的新值，不得永久滞留旧快照。
        let w1Task = try await fixture.gateWrite(model, ConfigKey.userName, "W1 Persisted")

        let generationBeforeW2 = model.captureSigningBaseline().writeGeneration
        try fixture.secondaryWriteGate.arm()
        let w2Task = Task {
            await model.write([(GlobalGitConfiguration.Key.signingKey, "KEY_W2_CANCEL")])
        }
        await until { model.captureSigningBaseline().writeGeneration > generationBeforeW2 }

        fixture.writeGate.release()
        await w1Task.value
        #expect(model.configuration.userName == "Initial Name")

        await fixture.secondaryWriteGate.arrival()
        w2Task.cancel()
        await w2Task.value
        await untilFinished { [model.idleReloadTask].compactMap { $0 } }

        #expect(model.configuration.userName == "W1 Persisted")
        #expect(model.failure == nil)

        // 3. 连环 `W1(ok) + W2(cancel) + W3(cancel)` 仍最终收敛，收敛后再遇单次取消不触发无谓读盘。
        try await Self.verifyChainedCancellationConvergenceAndReset(model: model, fixture: fixture)
    }

    /// 核对前序成功写随后遭遇失败写并经后续取消补刷，以及失败写跳过重读或失败重读中途取消时，
    /// 待补刷任务均同步最新磁盘配置且保留 `.write` 错误横幅。
    @Test("失败写经待补刷收敛时同步磁盘并保留写入错误")
    func globalConfigFailureWritePreservesErrorAndResyncsAfterPendingReload() async throws {
        let fixture = try GlobalConfigReloadRaceFixture()
        defer { fixture.cleanup() }

        let model = GlobalGitConfigModel(config: GlobalGitConfig(runner: fixture.runner), gpgSearchPaths: [])
        await model.reload()
        #expect(model.configuration.userName == "Initial Name")
        #expect(model.failure == nil)

        // 1. W1 成功写因 W2 在途跳过写后重读，随后 W2 写盘失败且其失败重读被 W3 打断后 W3 取消：
        //    待补刷任务收敛磁盘最新值且必须保留 W2 的 `.write` 错误横幅。
        try await Self.verifySuccessThenFailedWriteAndCancelPreservesWriteFailure(
            model: model,
            fixture: fixture
        )

        // 2. W1 写失败落盘时因 W2 在途跳过失败重读，随后 W2 取消归零：
        //    待补刷任务自动触发、同步最新磁盘值并保留 `.write` 错误横幅。
        try await Self.verifyFailedWriteSkippedReloadResyncsAfterConcurrentCancel(
            model: model,
            fixture: fixture
        )

        // 3. W1 写失败后进入失败重读且在中途被取消：
        //    由独立的待补刷任务补齐磁盘同步并保留 `.write` 错误横幅。
        try await Self.verifyFailedWriteCancelledDuringFailureReloadResyncs(
            model: model,
            fixture: fixture
        )
    }

    /// 核对 `selectCreatedGPGKey` 的全部基准冲突回退分支保留有效 `.write` 错误横幅、
    /// 在途写取消归零后由待补刷任务同步外部签名变更，并在抢先提交前序成功写快照时清空过期 `.write` 错误。
    @Test("选钥基准冲突回退按写盘结果保留或清空写入错误并在取消后同步外部变更")
    func globalConfigSelectCreatedKeyConflictPreservesFailureAndSyncsAfterCancel() async throws {
        let fixture = try GlobalConfigReloadRaceFixture()
        defer { fixture.cleanup() }

        let model = GlobalGitConfigModel(config: GlobalGitConfig(runner: fixture.runner), gpgSearchPaths: [])
        await model.reload()
        #expect(model.configuration.signingKey == "KEY_A")
        #expect(model.failure == nil)

        let newKey = Self.sampleKey(
            fingerprint: "11223344556677889900AABBCCDDEEFF00112233",
            signer: "Conflict Guard <conflict@example.invalid>"
        )

        // 1. 先序签名写失败显示 `.write` 错误横幅后，命中基准变化早退及无并发外部改写直提交均保留错误。
        try await Self.verifySelectCreatedKeyEarlyAndDirectConflictPreserveWriteFailure(
            model: model,
            fixture: fixture,
            newKey: newKey
        )

        // 2. 在途非签名写失败期间外部改写 `signingkey`，旧盘冲突回退保留 `.write` 错误；
        //    在途非签名写随后取消归零时，由待补刷任务同步外部 `signingkey` 变更并保留错误。
        try await Self.verifySelectCreatedKeyInFlightConflictPreservesFailureAndSyncsOnCancel(
            model: model,
            fixture: fixture,
            newKey: newKey
        )

        // 3. 前序写失败后成功写的写后重读尚未提交期间，选钥三条冲突回退抢先提交快照时均清空过期 `.write` 错误。
        try await Self.verifyConflictPreemptingPostWriteReloadClearsStaleFailure(
            model: model,
            fixture: fixture,
            newKey: newKey
        )
    }
}

// MARK: - Reload Race Helpers

extension SigningKeyCreationTests {
    /// 核对 `reload()` 迟到成功、迟到读失败及无并发时的正常读失败均按修订号与在途写守卫准确提交。
    private static func verifyConcurrentReloadAndWriteGuards(
        model: GlobalGitConfigModel,
        fixture: GlobalConfigReloadRaceFixture
    ) async throws {
        // 1. 迟到 `reload()` 成功返回旧快照不得覆写并发 `write` 的新值。
        try fixture.staleReadGate.arm()
        let staleReloadTask = Task { await model.reload() }
        await fixture.staleReadGate.arrival()

        await model.write([(GlobalGitConfiguration.Key.userName, "Fresh After Stale Reload")])
        #expect(model.configuration.userName == "Fresh After Stale Reload")
        #expect(model.failure == nil)

        fixture.staleReadGate.release()
        await staleReloadTask.value

        #expect(model.configuration.userName == "Fresh After Stale Reload")
        #expect(model.failure == nil)

        // 2. 迟到 `reload()` 读失败在并发 `write` 成功之后返回，不得覆写已清空的 `failure`。
        try fixture.failingReadGate.arm()
        let failingReloadTask = Task { await model.reload() }
        await fixture.failingReadGate.arrival()

        await model.write([(GlobalGitConfiguration.Key.userName, "Fresh After Failing Reload")])
        #expect(model.configuration.userName == "Fresh After Failing Reload")
        #expect(model.failure == nil)

        fixture.failingReadGate.release()
        await failingReloadTask.value

        #expect(model.configuration.userName == "Fresh After Failing Reload")
        #expect(model.failure == nil)

        // 3. 无并发写入干扰时，`reload()` 读失败仍正常记录 `.read` 错误并保留上一次有效配置。
        try fixture.failingReadGate.arm()
        let normalFailReloadTask = Task { await model.reload() }
        await fixture.failingReadGate.arrival()

        fixture.failingReadGate.release()
        await normalFailReloadTask.value

        #expect(model.failure?.operation == .read)
        #expect(model.configuration.userName == "Fresh After Failing Reload")
    }

    /// 核对在途非签名写期间 `selectCreatedGPGKey` 的旧盘冲突读在写结束后返回，不得回退已写入的新 `userName`。
    private static func verifySelectCreatedKeyStaleReadCannotRevertConcurrentWrite(
        model: GlobalGitConfigModel,
        fixture: GlobalConfigReloadRaceFixture,
        newKey: SigningKey
    ) async throws {
        let baseline = model.captureSigningBaseline()
        let writeTask = try await fixture.gateWrite(model, ConfigKey.userName, "W1 Fresh Name")

        // 在非签名写落盘前模拟外部进程修改磁盘签名密钥，使选钥旧读盘命中冲突分支。
        try fixture.writeConfig(name: "Initial Name", signingKey: "EXTERNAL_KEY")

        try fixture.staleReadGate.arm()
        let selectTask = Task {
            await model.selectCreatedGPGKey(newKey, expectedBaseline: baseline)
        }
        await fixture.staleReadGate.arrival()

        // 放行写盘并将写后 `reload()` 停在读闸门，确保选钥旧读盘在写计数归零后先返回。
        try fixture.postWriteReadGate.arm()
        fixture.writeGate.release()
        await fixture.postWriteReadGate.arrival()

        fixture.staleReadGate.release()
        let applyResult = await selectTask.value
        #expect(applyResult == .notApplied(reason: .configurationChanged, canRetry: true))

        fixture.postWriteReadGate.release()
        await writeTask.value

        #expect(model.configuration.userName == "W1 Fresh Name")
        #expect(model.configuration.signingKey == "EXTERNAL_KEY")
        #expect(model.failure == nil)
    }

    /// 核对在途非签名写失败期间 `selectCreatedGPGKey` 的延迟读失败返回，不得把 `.write` 错误覆盖为 `.read`。
    private static func verifySelectCreatedKeyDelayedReadErrorCannotOverwriteWriteFailure(
        model: GlobalGitConfigModel,
        fixture: GlobalConfigReloadRaceFixture,
        newKey: SigningKey
    ) async throws {
        let baseline = model.captureSigningBaseline()
        let writeFailTask = try await fixture.gateWrite(model, ConfigKey.userEmail, "fail-gated-sync")

        try fixture.failingReadGate.arm()
        let selectFailTask = Task {
            await model.selectCreatedGPGKey(newKey, expectedBaseline: baseline)
        }
        await fixture.failingReadGate.arrival()

        // 放行失败写并将失败后的重读停在读闸门，确保选钥延迟读失败在 `.write` 写入后返回。
        try fixture.postWriteReadGate.arm()
        fixture.writeGate.release()
        await fixture.postWriteReadGate.arrival()

        fixture.failingReadGate.release()
        let failResult = await selectFailTask.value
        #expect(failResult == .notApplied(reason: .writeFailed, canRetry: true))

        fixture.postWriteReadGate.release()
        await writeFailTask.value

        #expect(model.failure?.operation == .write)
        #expect(model.configuration.userName == "Failed Sync Name")
    }

    /// 核对签名写 W1 在途时排队签名写 W2 取消抬高 `signingWriteGeneration`，W1 随后失败归零仍重读磁盘。
    private static func verifyOutOfOrderSigningWriteFailureStillReloadsDisk(
        model: GlobalGitConfigModel,
        fixture: GlobalConfigReloadRaceFixture
    ) async throws {
        await model.reload()
        #expect(model.failure == nil)

        let w1Task = try await fixture.gateWrite(model, ConfigKey.signingKey, "KEY_FAIL_SYNC")

        let generationAfterW1 = model.captureSigningBaseline().writeGeneration
        let w2Task = Task {
            await model.write([(GlobalGitConfiguration.Key.signingKey, "KEY_W2_CANCELLED")])
        }
        await until { model.captureSigningBaseline().writeGeneration > generationAfterW1 }

        w2Task.cancel()
        await w2Task.value

        fixture.writeGate.release()
        await w1Task.value

        #expect(model.failure?.operation == .write)
        #expect(model.configuration.userName == "OutOfOrder Disk Sync")
    }

    /// 核对连环 `W1(ok) + W2(cancel) + W3(cancel)` 在前一次补刷被打断失败后仍能最终收敛，
    /// 且提交最新快照后 `pendingIdleReload` 已复位，后续单次取消不触发额外读盘。
    private static func verifyChainedCancellationConvergenceAndReset(
        model: GlobalGitConfigModel,
        fixture: GlobalConfigReloadRaceFixture
    ) async throws {
        let w1Task = try await fixture.gateWrite(model, ConfigKey.userName, "W1 Chained Persisted")

        let generationBeforeW2 = model.captureSigningBaseline().writeGeneration
        try fixture.secondaryWriteGate.arm()
        let w2Task = Task {
            await model.write([(GlobalGitConfiguration.Key.signingKey, "KEY_W2_CHAIN")])
        }
        await until { model.captureSigningBaseline().writeGeneration > generationBeforeW2 }

        fixture.writeGate.release()
        await w1Task.value
        await fixture.secondaryWriteGate.arrival()

        // 让 W2 取消触发的首轮补刷停在失败读闸门，期间再插入 W3 并取消，验证标记未被提前清空。
        try fixture.failingReadGate.arm()
        w2Task.cancel()
        await w2Task.value
        await fixture.failingReadGate.arrival()

        try fixture.secondaryWriteGate.arm()
        let w3Task = Task {
            await model.write([(GlobalGitConfiguration.Key.signingKey, "KEY_W3_CHAIN")])
        }
        await fixture.secondaryWriteGate.arrival()

        fixture.failingReadGate.release()
        w3Task.cancel()
        await w3Task.value
        await untilFinished { [model.idleReloadTask].compactMap { $0 } }

        #expect(model.configuration.userName == "W1 Chained Persisted")
        #expect(model.failure == nil)

        // 收敛后单次取消写不得再触发任何额外读盘。
        let readCountAfterConvergence = fixture.readCount()
        let postResetCancelTask = try await fixture.gateWrite(model, ConfigKey.userName, "Post Reset Cancelled")

        postResetCancelTask.cancel()
        await postResetCancelTask.value
        await untilFinished { [model.idleReloadTask].compactMap { $0 } }

        #expect(fixture.readCount() == readCountAfterConvergence)
        #expect(model.configuration.userName == "W1 Chained Persisted")
    }

    /// 核对 `W1(ok, 跳过 reload) → W2(fail 写盘并进入失败重读) → W3(cancel)` 收尾后同步磁盘且保留 `.write` 错误。
    private static func verifySuccessThenFailedWriteAndCancelPreservesWriteFailure(
        model: GlobalGitConfigModel,
        fixture: GlobalConfigReloadRaceFixture
    ) async throws {
        // 先让 W1 停在写闸门，再启动失败签名写 W2 停在次级写闸门，形成 W1 写完时 W2 仍在途。
        let w1Task = try await fixture.gateWrite(model, ConfigKey.userName, "W1 Before Failed W2")

        let generationBeforeW2 = model.captureSigningBaseline().writeGeneration
        try fixture.secondaryWriteGate.arm()
        let w2Task = Task {
            await model.write([(GlobalGitConfiguration.Key.signingKey, "KEY_FAIL_SYNC")])
        }
        await until { model.captureSigningBaseline().writeGeneration > generationBeforeW2 }

        // 放行 W1：因 W2 在途跳过写后重读，内存保持旧值并带有待补刷标记。
        fixture.writeGate.release()
        await w1Task.value
        #expect(model.configuration.userName == "Initial Name")

        // W1 释放全局配置写锁后 W2 才进入子进程并停在次级写闸门。
        await fixture.secondaryWriteGate.arrival()

        // 放行 W2 并将其失败重读停在读闸门，随即让 W3 进入在途以使 W2 的失败重读失效。
        try fixture.postWriteReadGate.arm()
        fixture.secondaryWriteGate.release()
        await fixture.postWriteReadGate.arrival()
        #expect(model.failure?.operation == .write)

        let w3Task = try await fixture.gateWrite(model, ConfigKey.userName, "W3 Cancelled After Failure")

        fixture.postWriteReadGate.release()
        await w2Task.value
        #expect(model.configuration.userName == "Initial Name")

        // 取消 W3 归零在途写，触发待补刷任务收敛磁盘值并保持 W2 的 `.write` 错误横幅。
        w3Task.cancel()
        await w3Task.value
        await untilFinished { [model.idleReloadTask].compactMap { $0 } }

        #expect(model.configuration.userName == "OutOfOrder Disk Sync")
        #expect(model.failure?.operation == .write)
    }

    /// 核对 `W1(fail 落盘且因 W2 在途跳过失败重读) → W2(cancel)` 自动触发待补刷同步磁盘并保留 `.write` 错误。
    private static func verifyFailedWriteSkippedReloadResyncsAfterConcurrentCancel(
        model: GlobalGitConfigModel,
        fixture: GlobalConfigReloadRaceFixture
    ) async throws {
        try fixture.writeConfig(name: "Initial Name", signingKey: "KEY_A")
        await model.reload()
        #expect(model.configuration.userName == "Initial Name")
        #expect(model.failure == nil)

        // 启动失败写 W1 停在写闸门，再让 W2 排队停在次级写闸门。
        let w1Task = try await fixture.gateWrite(model, ConfigKey.userEmail, "fail-gated-sync")

        let generationBeforeW2 = model.captureSigningBaseline().writeGeneration
        try fixture.secondaryWriteGate.arm()
        let w2Task = Task {
            await model.write([(GlobalGitConfiguration.Key.signingKey, "KEY_W2_CANCEL")])
        }
        await until { model.captureSigningBaseline().writeGeneration > generationBeforeW2 }

        // 放行 W1：写盘失败并记录 `.write` 错误，但因 W2 在途跳过失败重读。
        fixture.writeGate.release()
        await w1Task.value
        #expect(model.failure?.operation == .write)
        #expect(model.configuration.userName == "Initial Name")

        // W1 释放全局配置写锁后 W2 进入子进程并停在次级写闸门；随即取消 W2 归零在途写。
        await fixture.secondaryWriteGate.arrival()
        w2Task.cancel()
        await w2Task.value
        await untilFinished { [model.idleReloadTask].compactMap { $0 } }

        #expect(model.configuration.userName == "Failed Sync Name")
        #expect(model.failure?.operation == .write)
    }

    /// 核对 `W1(fail)` 失败重读在中途被取消时，由待补刷任务完成磁盘同步并保留 `.write` 错误。
    private static func verifyFailedWriteCancelledDuringFailureReloadResyncs(
        model: GlobalGitConfigModel,
        fixture: GlobalConfigReloadRaceFixture
    ) async throws {
        try fixture.writeConfig(name: "Before Cancelled Failure Reload", signingKey: "KEY_A")
        await model.reload()
        #expect(model.configuration.userName == "Before Cancelled Failure Reload")
        #expect(model.failure == nil)

        let w1Task = try await fixture.gateWrite(model, ConfigKey.userEmail, "fail-gated-sync")

        // 放行 W1 使其写盘失败后进入失败重读并停在读闸门，随即取消 W1 任务。
        try fixture.postWriteReadGate.arm()
        fixture.writeGate.release()
        await fixture.postWriteReadGate.arrival()
        #expect(model.failure?.operation == .write)
        #expect(model.configuration.userName == "Before Cancelled Failure Reload")

        w1Task.cancel()
        await w1Task.value
        await untilFinished { [model.idleReloadTask].compactMap { $0 } }

        #expect(model.configuration.userName == "Failed Sync Name")
        #expect(model.failure?.operation == .write)
    }

    /// 核对先序签名写失败后 `selectCreatedGPGKey` 命中基准变化早退及无并发外部改写直提交时，均保留 `.write` 错误。
    private static func verifySelectCreatedKeyEarlyAndDirectConflictPreserveWriteFailure(
        model: GlobalGitConfigModel,
        fixture: GlobalConfigReloadRaceFixture,
        newKey: SigningKey
    ) async throws {
        // 1. 先序签名写失败显示 `.write` 横幅后，以旧基准调用 `selectCreatedGPGKey` 命中早退分支。
        let staleBaseline = model.captureSigningBaseline()
        await model.write([(GlobalGitConfiguration.Key.signingKey, "KEY_FAIL_SYNC")])
        #expect(model.failure?.operation == .write)
        #expect(model.configuration.userName == "OutOfOrder Disk Sync")

        let earlyResult = await model.selectCreatedGPGKey(newKey, expectedBaseline: staleBaseline)
        #expect(earlyResult == .notApplied(reason: .configurationChanged, canRetry: true))
        #expect(model.failure?.operation == .write)
        #expect(model.configuration.userName == "OutOfOrder Disk Sync")

        // 2. 仍显示 `.write` 横幅时外部改写磁盘 `signingkey`，直提交冲突快照同样保留 `.write` 错误。
        let directBaseline = model.captureSigningBaseline()
        try fixture.writeConfig(name: "OutOfOrder Disk Sync", signingKey: "EXTERNAL_DIRECT_KEY")

        let directResult = await model.selectCreatedGPGKey(newKey, expectedBaseline: directBaseline)
        #expect(directResult == .notApplied(reason: .configurationChanged, canRetry: true))
        #expect(model.configuration.signingKey == "EXTERNAL_DIRECT_KEY")
        #expect(model.failure?.operation == .write)
    }

    /// 核对在途非签名写失败或随后取消期间，外部改写磁盘 `signingkey` 使 `selectCreatedGPGKey` 命中冲突回退时，
    /// 失败写场景保留 `.write` 错误，取消写场景归零后由待补刷任务同步外部 `signingkey` 变更。
    private static func verifySelectCreatedKeyInFlightConflictPreservesFailureAndSyncsOnCancel(
        model: GlobalGitConfigModel,
        fixture: GlobalConfigReloadRaceFixture,
        newKey: SigningKey
    ) async throws {
        try fixture.writeConfig(name: "Initial Name", signingKey: "KEY_A")
        await model.reload()
        #expect(model.failure == nil)

        // 1. 在途非签名写失败期间外部改写 `signingkey`：`selectCreatedGPGKey` 读到旧盘冲突走回退重读并保留 `.write` 错误。
        let failRaceBaseline = model.captureSigningBaseline()
        let writeFailTask = try await fixture.gateWrite(model, ConfigKey.userEmail, "fail-gated-sync")

        try fixture.writeConfig(name: "Initial Name", signingKey: "EXTERNAL_FAIL_RACE_KEY")

        try fixture.staleReadGate.arm()
        let selectFailRaceTask = Task {
            await model.selectCreatedGPGKey(newKey, expectedBaseline: failRaceBaseline)
        }
        await fixture.staleReadGate.arrival()

        fixture.writeGate.release()
        await writeFailTask.value
        #expect(model.failure?.operation == .write)
        #expect(model.configuration.userName == "Failed Sync Name")

        fixture.staleReadGate.release()
        let failRaceResult = await selectFailRaceTask.value
        #expect(failRaceResult == .notApplied(reason: .configurationChanged, canRetry: true))
        #expect(model.failure?.operation == .write)
        #expect(model.configuration.userName == "Failed Sync Name")
        #expect(model.configuration.signingKey == "EXTERNAL_FAIL_RACE_KEY")

        // 2. 在途非签名写随后取消而非失败：冲突回退登记保错补刷，取消归零后同步外部 `signingkey` 且保留 `.write` 错误。
        let cancelRaceBaseline = model.captureSigningBaseline()
        let writeCancelTask = try await fixture.gateWrite(model, ConfigKey.userName, "Cancelled NonSigning Write")

        try fixture.writeConfig(name: "Failed Sync Name", signingKey: "EXTERNAL_CANCEL_SYNC_KEY")

        let cancelRaceResult = await model.selectCreatedGPGKey(newKey, expectedBaseline: cancelRaceBaseline)
        #expect(cancelRaceResult == .notApplied(reason: .configurationChanged, canRetry: true))
        #expect(model.configuration.signingKey == "EXTERNAL_FAIL_RACE_KEY")

        writeCancelTask.cancel()
        await writeCancelTask.value
        await untilFinished { [model.idleReloadTask].compactMap { $0 } }

        #expect(model.configuration.signingKey == "EXTERNAL_CANCEL_SYNC_KEY")
        #expect(model.failure?.operation == .write)
    }

    /// 核对前序写失败后，成功写的写后重读停在读闸门期间，
    /// `selectCreatedGPGKey` 的早退、直提交与过期旧读回退重读三条冲突分支抢先提交时均清空过期 `.write` 错误。
    private static func verifyConflictPreemptingPostWriteReloadClearsStaleFailure(
        model: GlobalGitConfigModel,
        fixture: GlobalConfigReloadRaceFixture,
        newKey: SigningKey
    ) async throws {
        // 依次覆盖：早退（签名写抬高代次）、直提交（写后外部改盘）、`else` 回退重读（写前旧读过期）。
        let scenarios: [(key: String, value: String, beforeKey: String?, afterKey: String?, expectedKey: String)] = [
            (GlobalGitConfiguration.Key.signingKey, "KEY_W1_EARLY", nil, nil, "KEY_W1_EARLY"),
            (GlobalGitConfiguration.Key.userName, "W1 Direct Name", nil, "EXTERNAL_DIRECT", "EXTERNAL_DIRECT"),
            (GlobalGitConfiguration.Key.userName, "W1 Else Name", "EXTERNAL_ELSE", nil, "EXTERNAL_ELSE"),
        ]

        for scenario in scenarios {
            try fixture.writeConfig(name: "Initial Name", signingKey: "KEY_A")
            await model.reload()
            await model.write([(GlobalGitConfiguration.Key.userEmail, "fail-and-sync-name")])
            #expect(model.failure?.operation == .write)

            let baseline = model.captureSigningBaseline()
            let writeTask = try await fixture.gateWrite(model, scenario.key, scenario.value)

            var inFlightSelect: Task<CreateGPGKeyDialog.FormState.ApplyResult, Never>? = nil

            if let beforeKey = scenario.beforeKey {
                try fixture.writeConfig(name: "W2 Disk Synced Name", signingKey: beforeKey)
                try fixture.staleReadGate.arm()
                inFlightSelect = Task { await model.selectCreatedGPGKey(newKey, expectedBaseline: baseline) }
                await fixture.staleReadGate.arrival()
            }

            try fixture.postWriteReadGate.arm()
            fixture.writeGate.release()
            await fixture.postWriteReadGate.arrival()
            #expect(model.failure?.operation == .write)

            if let afterKey = scenario.afterKey {
                try fixture.writeConfig(name: scenario.value, signingKey: afterKey)
            }

            let result: CreateGPGKeyDialog.FormState.ApplyResult

            if let inFlightSelect {
                fixture.staleReadGate.release()
                result = await inFlightSelect.value
            } else {
                result = await model.selectCreatedGPGKey(newKey, expectedBaseline: baseline)
            }

            fixture.postWriteReadGate.release()
            await writeTask.value

            #expect(result == .notApplied(reason: .configurationChanged, canRetry: true))
            #expect(model.configuration.signingKey == scenario.expectedKey)
            #expect(model.failure == nil)

            if scenario.key == GlobalGitConfiguration.Key.userName {
                #expect(model.configuration.userName == scenario.value)
            }
        }
    }
}

/// 全局配置键命名空间简写，避免测试场景中重复长前缀。
private typealias ConfigKey = GlobalGitConfiguration.Key

// MARK: - GlobalConfigReloadRaceFixture

/// 隔离验证 `GlobalGitConfigModel` 并发写后重载、选钥读竞态与取消补刷的多闸门夹具。
@MainActor
private struct GlobalConfigReloadRaceFixture {
    /// 临时根目录。
    let directory: URL

    /// 隔离的全局配置文件路径，可供测试模拟外部进程直接改写磁盘。
    let configFile: URL

    /// 记录 `--get-regexp` 读盘调用次数的计数文件。
    let readCountFile: URL

    /// 拦截 `--get-regexp` 并先采集旧盘快照再认领的进程闸门。
    let staleReadGate: ProcessGate

    /// 拦截写后或失败重读 `--get-regexp` 并先采集快照再认领的第二读闸门。
    let postWriteReadGate: ProcessGate

    /// 拦截 `--get-regexp` 并在放行后返回失败退出码的进程闸门。
    let failingReadGate: ProcessGate

    /// 拦截首个在途配置写入（含同步改盘失败写）的写闸门。
    let writeGate: ProcessGate

    /// 拦截并发排队中的次级配置写入以便精确触发取消的写闸门。
    let secondaryWriteGate: ProcessGate

    /// 指向隔离全局配置与多闸门 `git` 包装脚本的执行器。
    let runner: GitRunner

    /// 创建隔离全局配置、多道闸门与受控 `git` 包装脚本。
    init() throws {
        directory = try FileViewsTests.temporaryDirectory()

        let gateDir = directory.appending(path: "gates")
        let snapshotFile = directory.appending(path: "stale-read.bin")
        let postWriteSnapshotFile = directory.appending(path: "post-write-read.bin")
        try FileManager.default.createDirectory(at: gateDir, withIntermediateDirectories: true)

        readCountFile = directory.appending(path: "read-count.log")
        staleReadGate = try ProcessGate(in: gateDir, name: "stale-read")
        postWriteReadGate = try ProcessGate(in: gateDir, name: "post-write-read")
        failingReadGate = try ProcessGate(in: gateDir, name: "failing-read")
        writeGate = try ProcessGate(in: gateDir, name: "write")
        secondaryWriteGate = try ProcessGate(in: gateDir, name: "secondary-write")

        configFile = directory.appending(path: "gitconfig")
        try Data("[user]\n\tname = Initial Name\n\tsigningkey = KEY_A\n".utf8).write(to: configFile)

        let gitScript = try Self.writeWrapperScript(
            at: directory.appending(path: "reload-race-git"),
            files: (snapshotFile, postWriteSnapshotFile, readCountFile),
            gates: (staleReadGate, postWriteReadGate, failingReadGate, writeGate, secondaryWriteGate)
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

    /// 向隔离全局配置文件写入指定的 `user.name` 与 `user.signingkey`。
    func writeConfig(name: String, signingKey: String) throws {
        try Data("[user]\n\tname = \(name)\n\tsigningkey = \(signingKey)\n".utf8).write(to: configFile)
    }

    /// 武装主写闸门、启动单键配置写入并等待子进程报到。
    func gateWrite(
        _ model: GlobalGitConfigModel,
        _ key: String,
        _ value: String
    ) async throws -> Task<Void, Never> {
        try writeGate.arm()
        let task = Task { await model.write([(key, value)]) }
        await writeGate.arrival()
        return task
    }

    /// 返回迄今为止包装脚本收到的 `--get-regexp` 读盘调用次数。
    func readCount() -> Int {
        guard let content = try? String(contentsOf: readCountFile, encoding: .utf8) else {
            return 0
        }

        return content.split(separator: "\n").count
    }

    /// 放行全部闸门并清理临时目录。
    func cleanup() {
        staleReadGate.release()
        postWriteReadGate.release()
        failingReadGate.release()
        writeGate.release()
        secondaryWriteGate.release()
        try? FileManager.default.removeItem(at: directory)
    }
}

extension GlobalConfigReloadRaceFixture {
    /// 生成先按进程 PID 隔离采集读快照再认领闸门的 shell 片段，避免与并发写盘发生竞态。
    private static func snapshotReadScriptBlock(gate: ProcessGate, snapshotFile: URL) -> String {
        let quotedSnapshot = GitRunner.shellQuoted(snapshotFile.path)

        return """
            if \(gate.armed); then
                snapshot=\(quotedSnapshot).$$
                /usr/bin/git "$@" > "$snapshot"
                if \(gate.claim); then
                    \(gate.hold)
                    cat "$snapshot"
                    rm -f "$snapshot"
                    exit 0
                fi
                rm -f "$snapshot"
            fi
            """
    }

    /// 写入受控 `git` 包装脚本：在 `claim` 之前以进程 PID 隔离采集读快照，杜绝与并发写盘的竞态。
    private static func writeWrapperScript(
        at url: URL,
        files: (staleSnapshot: URL, postWriteSnapshot: URL, readCount: URL),
        gates: (
            staleRead: ProcessGate,
            postWriteRead: ProcessGate,
            failingRead: ProcessGate,
            write: ProcessGate,
            secondaryWrite: ProcessGate
        )
    ) throws -> URL {
        let quotedReadCount = GitRunner.shellQuoted(files.readCount.path)
        let staleReadBlock = snapshotReadScriptBlock(gate: gates.staleRead, snapshotFile: files.staleSnapshot)
        let postWriteReadBlock = snapshotReadScriptBlock(
            gate: gates.postWriteRead,
            snapshotFile: files.postWriteSnapshot
        )

        let script = """
            #!/bin/sh
            set -eu

            is_fail_and_sync=0
            is_fail_gated_sync=0
            is_key_fail_sync=0
            is_read=0
            is_write=0

            for arg in "$@"; do
                if [ "$arg" = "fail-and-sync-name" ]; then is_fail_and_sync=1; fi
                if [ "$arg" = "fail-gated-sync" ]; then is_fail_gated_sync=1; fi
                if [ "$arg" = "KEY_FAIL_SYNC" ]; then is_key_fail_sync=1; fi
                if [ "$arg" = "--get-regexp" ]; then is_read=1; fi
                if [ "$arg" = "--replace-all" ] || [ "$arg" = "--unset-all" ]; then is_write=1; fi
            done

            if [ "$is_fail_and_sync" = "1" ]; then
                /usr/bin/git config --global --replace-all -- user.name "W2 Disk Synced Name"
                printf 'simulated concurrent write failure\\n' >&2
                exit 2
            fi

            if [ "$is_fail_gated_sync" = "1" ] || [ "$is_key_fail_sync" = "1" ]; then
                if \(gates.write.armed) && \(gates.write.claim); then
                    \(gates.write.hold)
                elif \(gates.secondaryWrite.armed) && \(gates.secondaryWrite.claim); then
                    \(gates.secondaryWrite.hold)
                fi
                if [ "$is_key_fail_sync" = "1" ]; then
                    /usr/bin/git config --global --replace-all -- user.name "OutOfOrder Disk Sync"
                else
                    /usr/bin/git config --global --replace-all -- user.name "Failed Sync Name"
                fi
                printf 'simulated gated write failure\\n' >&2
                exit 2
            fi

            if [ "$is_write" = "1" ]; then
                if \(gates.write.armed) && \(gates.write.claim); then
                    \(gates.write.hold)
                elif \(gates.secondaryWrite.armed) && \(gates.secondaryWrite.claim); then
                    \(gates.secondaryWrite.hold)
                fi
            fi

            if [ "$is_read" = "1" ]; then
                printf 'x\\n' >> \(quotedReadCount)
            \(staleReadBlock)
            \(postWriteReadBlock)
                if \(gates.failingRead.armed) && \(gates.failingRead.claim); then
                    \(gates.failingRead.hold)
                    printf 'simulated delayed read failure\\n' >&2
                    exit 2
                fi
            fi

            exec /usr/bin/git "$@"
            """

        try Data(script.utf8).write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
        return url
    }
}
