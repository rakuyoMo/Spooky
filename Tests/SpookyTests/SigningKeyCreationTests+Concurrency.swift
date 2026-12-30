import Foundation
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyDomain
@testable import SpookyMacAdapters

// MARK: - Concurrency, Cancellation & Transaction Tests

extension SigningKeyCreationTests {
    /// 核对打开对话框捕获基准后，在途手动 `model.write`（尚未落盘）与 `A → B → A` 往返改写均被基准代次拦截，
    /// 不覆盖在途修改且在写盘完成后按最新基准重试成功。
    @Test("在途手动写入与往返改写均由基准代次拦截且重放无假冲突")
    func globalConfigBaselineDetectsInFlightWriteAndRoundTripEdit() async throws {
        let directory = try FileViewsTests.temporaryDirectory()

        defer {
            try? FileManager.default.removeItem(at: directory)
        }

        let writeGate = try ProcessGate(in: directory)

        defer {
            writeGate.release()
        }

        let newFingerprint = "99887766554433221100AABBCCDDEEFF00112233"
        let mockGPG = try Self.writeModernListingGPG(
            at: directory.appending(path: "mock-gpg"),
            fingerprint: newFingerprint
        )

        let configFile = directory.appending(path: "gitconfig")
        try Data("[gpg]\n\tprogram = \(mockGPG.path)\n[user]\n\tsigningkey = KEY_A\n".utf8)
            .write(to: configFile)

        let readDuringInFlightMarker = directory.appending(path: "read-during-inflight")
        let gitScript = try Self.writeInFlightKeyBGitWrapper(
            in: directory,
            writeGate: writeGate,
            readMarker: readDuringInFlightMarker
        )

        let runner = Self.isolatedGlobalConfigRunner(
            in: directory,
            configFile: configFile,
            executablePath: gitScript.path
        )

        let model = GlobalGitConfigModel(config: GlobalGitConfig(runner: runner), gpgSearchPaths: [])
        await model.reload()

        let newKey = Self.sampleKey(fingerprint: newFingerprint, signer: "Global User <global@example.invalid>")

        // 1. 捕获基准后启动手动写 `KEY_B` 并将其停在 `writeGate`：调用 `selectCreatedGPGKey` 须立刻冲突且不覆盖 `KEY_B`。
        let baselineInFlight = model.captureSigningBaseline()
        try writeGate.arm()
        let manualWrite = Task { await model.write([(GlobalGitConfiguration.Key.signingKey, "KEY_B")]) }
        await writeGate.arrival()

        let inFlightResult = await model.selectCreatedGPGKey(newKey, expectedBaseline: baselineInFlight)
        #expect(inFlightResult == .notApplied(reason: .configurationChanged, canRetry: true))
        #expect(!FileManager.default.fileExists(atPath: readDuringInFlightMarker.path))

        writeGate.release()
        await manualWrite.value
        #expect(try await GlobalGitConfig(runner: runner).read().signingKey == "KEY_B")
        #expect(model.configuration.signingKey == "KEY_B")

        // 2. 捕获基准后做 `KEY_B → KEY_A → KEY_B` 往返改写：虽值相同但代次已前进，仍须判冲突。
        let baselineRoundTrip = model.captureSigningBaseline()
        await model.write([(GlobalGitConfiguration.Key.signingKey, "KEY_A")])
        await model.write([(GlobalGitConfiguration.Key.signingKey, "KEY_B")])

        let roundTripResult = await model.selectCreatedGPGKey(newKey, expectedBaseline: baselineRoundTrip)
        #expect(roundTripResult == .notApplied(reason: .configurationChanged, canRetry: true))
        #expect(try await GlobalGitConfig(runner: runner).read().signingKey == "KEY_B")

        // 3. 在 `KEY_B` 落盘后以当下最新 `captureSigningBaseline()` 重试应用：无假冲突并成功落盘。
        let retryBaseline = model.captureSigningBaseline()
        let retryResult = await model.selectCreatedGPGKey(newKey, expectedBaseline: retryBaseline)
        #expect(retryResult == .applied)
        #expect(try await GlobalGitConfig(runner: runner).read().signingKey == newFingerprint)
        #expect(model.configuration.signingKey == newFingerprint)
        #expect(model.configuration.signingFormat == .openpgp)
    }

    /// 核对 `GitSigningRows` 的 GPG 程序选择器读取 `effectiveGPGProgram`，并在修改或清空时同步移除遮蔽的 `gpg.openpgp.program`。
    @Test("GitSigningRows 的 GPG 程序选择器展示 effectiveGPGProgram 并同步清除 gpg.openpgp.program")
    func gitSigningRowsGPGProgramPickerFollowsAndClearsOpenPGPProgram() async throws {
        let directory = try FileViewsTests.temporaryDirectory()

        defer {
            try? FileManager.default.removeItem(at: directory)
        }

        let openPGPGPG = try Self.writeModernListingGPG(
            at: directory.appending(path: "openpgp-gpg"),
            fingerprint: "11223344556677889900AABBCCDDEEFF11223344"
        )
        let legacyGPG = try Self.writeModernListingGPG(
            at: directory.appending(path: "legacy-gpg"),
            fingerprint: "22334455667788990011AABBCCDDEEFF11223344"
        )
        let replacementGPG = try Self.writeModernListingGPG(
            at: directory.appending(path: "replacement-gpg"),
            fingerprint: "33445566778899001122AABBCCDDEEFF11223344"
        )

        let configFile = directory.appending(path: "gitconfig")
        try Data("[gpg \"openpgp\"]\n\tprogram = \(openPGPGPG.path)\n".utf8).write(to: configFile)

        let runner = Self.isolatedGlobalConfigRunner(in: directory, configFile: configFile)
        let model = GlobalGitConfigModel(config: GlobalGitConfig(runner: runner), gpgSearchPaths: [])
        await model.reload()

        let rows = GitSigningRows(model: model)

        // 1. 仅配置 `gpg.openpgp.program` 时下拉框展示该有效程序，并将其纳入候选项列表。
        #expect(rows.selectedGPGProgram == openPGPGPG.path)
        #expect(rows.gpgProgramOptions.contains(openPGPGPG.path))

        // 2. `gpg.openpgp.program` 排在 `gpg.program` 后时，切换为新程序必须同步清除 `gpg.openpgp.program` 使新值真正生效。
        try Data(
            "[gpg]\n\tprogram = \(legacyGPG.path)\n[gpg \"openpgp\"]\n\tprogram = \(openPGPGPG.path)\n".utf8
        )
        .write(to: configFile)
        await model.reload()
        #expect(rows.selectedGPGProgram == openPGPGPG.path)

        await rows.applyGPGProgramSelection(replacementGPG.path)
        #expect(model.configuration.gpgProgram == replacementGPG.path)
        #expect(model.configuration.gpgOpenpgpProgram == nil)
        #expect(model.configuration.effectiveGPGProgram == replacementGPG.path)
        #expect(rows.selectedGPGProgram == replacementGPG.path)

        // 3. `gpg.openpgp.program` 为纯空白遮蔽旧值时，设置新程序同样清掉遮蔽并立即生效。
        try Data(
            "[gpg]\n\tprogram = \(legacyGPG.path)\n[gpg \"openpgp\"]\n\tprogram = \"   \"\n".utf8
        )
        .write(to: configFile)
        await model.reload()
        #expect(rows.selectedGPGProgram == nil)

        await rows.applyGPGProgramSelection(replacementGPG.path)
        #expect(model.configuration.effectiveGPGProgram == replacementGPG.path)

        // 4. 清空选择器同步删除 `gpg.program` 与 `gpg.openpgp.program`。
        try Data(
            "[gpg]\n\tprogram = \(legacyGPG.path)\n[gpg \"openpgp\"]\n\tprogram = \(openPGPGPG.path)\n".utf8
        )
        .write(to: configFile)
        await model.reload()

        await rows.applyGPGProgramSelection("")
        #expect(model.configuration.gpgProgram == nil)
        #expect(model.configuration.gpgOpenpgpProgram == nil)
        #expect(model.configuration.effectiveGPGProgram == nil)
    }

    /// 核对 `GitSigningRows.gpgNotice(for:searchPaths:)` 对搜索目录中的裸命令名与 `SigningKeys.resolveLocalGPG` 判定完全一致。
    @Test("GitSigningRows.gpgNotice 对裸命令名与 resolveLocalGPG 判定一致")
    func gitSigningRowsGPGNoticeMatchesResolveLocalGPGForBareCommandNames() async throws {
        let directory = try FileViewsTests.temporaryDirectory()

        defer {
            try? FileManager.default.removeItem(at: directory)
        }

        let modernDir = directory.appending(path: "modern")
        let outdatedDir = directory.appending(path: "outdated")
        let invalidDir = directory.appending(path: "invalid")
        let emptyDir = directory.appending(path: "empty")

        for subDir in [modernDir, outdatedDir, invalidDir, emptyDir] {
            try FileManager.default.createDirectory(at: subDir, withIntermediateDirectories: true)
        }

        _ = try Self.writeModernListingGPG(
            at: modernDir.appending(path: "gpg2"),
            fingerprint: "11223344556677889900AABBCCDDEEFF00112233"
        )

        let outdatedGPG2 = outdatedDir.appending(path: "gpg2")
        try Data("#!/bin/sh\nprintf 'gpg (GnuPG) 2.0.30\\n'\n".utf8).write(to: outdatedGPG2)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: outdatedGPG2.path)

        let invalidGPG2 = invalidDir.appending(path: "gpg2")
        try Data("#!/bin/sh\nprintf 'not gnupg\\n'\n".utf8).write(to: invalidGPG2)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: invalidGPG2.path)

        // 1. 搜索目录中存在满足最低版本的 `gpg2`：与 `resolveLocalGPG` 一致返回 nil，不误报黄色警告。
        let availability = await SigningKeys.resolveLocalGPG(
            configuredProgram: "gpg2",
            searchPaths: [modernDir.path]
        )

        #expect(
            availability
                == .available(
                    program: modernDir.appending(path: "gpg2").path,
                    version: GnuPGVersion(major: 2, minor: 4, patch: 5)
                )
        )
        #expect(await GitSigningRows.gpgNotice(for: "gpg2", searchPaths: [modernDir.path]) == nil)

        // 2. 搜索目录中 `gpg2` 低于最低版本 2.1.0：返回 `.outdatedGPG`。
        #expect(
            await GitSigningRows.gpgNotice(for: "gpg2", searchPaths: [outdatedDir.path])
                == .outdatedGPG(path: "gpg2", version: GnuPGVersion(major: 2, minor: 0, patch: 30))
        )

        // 3. 搜索目录中缺失或不是有效 GnuPG：返回 `.invalidGPG`。
        #expect(await GitSigningRows.gpgNotice(for: "gpg2", searchPaths: [emptyDir.path]) == .invalidGPG("gpg2"))
        #expect(await GitSigningRows.gpgNotice(for: "gpg2", searchPaths: [invalidDir.path]) == .invalidGPG("gpg2"))

        // 4. 未配置或纯空白（含换行与回车）配置：返回 nil，不触发默认搜索误判。
        #expect(await GitSigningRows.gpgNotice(for: nil, searchPaths: [emptyDir.path]) == nil)
        #expect(await GitSigningRows.gpgNotice(for: "   ", searchPaths: [emptyDir.path]) == nil)
        #expect(await GitSigningRows.gpgNotice(for: "\n", searchPaths: [outdatedDir.path]) == nil)
        #expect(await GitSigningRows.gpgNotice(for: "\r\n \t", searchPaths: [outdatedDir.path]) == nil)
    }

    /// 核对取消 `reloadKeys`、`reloadGPGAvailability`、`selectCreatedGPGKey` 与 `UserProfileEditor.FormState` 刷新/应用时，
    /// 保留既有列表与可用状态、不写假错误横幅且不误改草稿密钥。
    @Test("全局配置与身份档案异步刷新及写回取消时不清空列表、不降级状态且不写假错误")
    func cancellationPreservesKeysAvailabilityDraftAndAvoidsFalseFailure() async throws {
        let fixture = try CancellationTestFixture()
        defer { fixture.cleanup() }

        let model = GlobalGitConfigModel(config: GlobalGitConfig(runner: fixture.runner), gpgSearchPaths: [])
        await model.reload()
        await model.reloadKeys()
        await model.reloadGPGAvailability()

        let initialKeys = model.keys
        let initialAvailability = model.gpgAvailability
        #expect(!initialKeys.isEmpty)
        #expect(
            initialAvailability
                == .available(
                    program: fixture.gatedGPG.path,
                    version: GnuPGVersion(major: 2, minor: 4, patch: 5)
                )
        )

        // 1. 取消 `reloadKeys()`、`reloadGPGAvailability()` 与 `selectCreatedGPGKey()` 均不得破坏既有状态或写入假错误。
        try fixture.listGate.arm()
        let cancelKeysTask = Task { await model.reloadKeys() }
        await fixture.listGate.arrival()
        cancelKeysTask.cancel()
        fixture.listGate.release()
        await cancelKeysTask.value
        #expect(model.keys == initialKeys)

        try fixture.versionGate.arm()
        let cancelAvailabilityTask = Task { await model.reloadGPGAvailability() }
        await fixture.versionGate.arrival()
        cancelAvailabilityTask.cancel()
        fixture.versionGate.release()
        await cancelAvailabilityTask.value
        #expect(model.gpgAvailability == initialAvailability)

        let newKey = Self.sampleKey(fingerprint: fixture.fingerprint, signer: "Cancel Test <cancel@example.invalid>")
        let baseline = model.captureSigningBaseline()
        try fixture.configGate.arm()
        let cancelApplyTask = Task { await model.selectCreatedGPGKey(newKey, expectedBaseline: baseline) }
        await fixture.configGate.arrival()
        cancelApplyTask.cancel()
        fixture.configGate.release()
        _ = await cancelApplyTask.value
        #expect(model.failure == nil)
        #expect(model.keys == initialKeys)

        // 2. 身份档案编辑框取消刷新与取消应用时，保留既有密钥列表、可用状态与原草稿密钥。
        try await Self.verifyUserProfileEditorCancellation(
            fixture: fixture,
            expectedAvailability: initialAvailability
        )
    }

    /// 核对 `.generating` 阶段 `cleanupOnDisappear` 先于 `createLocalKey` 返回执行时，
    /// 已落盘的本机密钥仍精确触发一次 `onCancelAfterLocalCreate()` 且绝不继续应用配置。
    @Test("生成尾声关窗竞态仍精确刷新本机密钥列表")
    func cleanupOnDisappearDuringGeneratingStillRefreshesAfterLocalKeyCreated() async {
        let createdKey = Self.sampleKey(
            fingerprint: "5566778899AABBCCDDEEFF001122334455667788",
            signer: "Race User <race@example.invalid>"
        )

        let started = AsyncSignal()
        let release = AsyncSignal()
        var refreshCount = 0
        var applyCount = 0
        var closeCount = 0

        let form = CreateGPGKeyDialog.FormState(
            name: "Race User",
            email: "race@example.invalid",
            repository: nil,
            operations: .local { _ in
                started.signal()
                await release.wait()
                return createdKey
            },
            onCreated: { _ in
                applyCount += 1
                return .applied
            },
            onCancelAfterLocalCreate: {
                refreshCount += 1
            }
        )

        let createTask = Task { await form.runCreate { closeCount += 1 } }
        await started.wait()

        // 此时仍在 `.generating`，先触发视图消失收尾，再让本机密钥创建成功返回。
        form.cleanupOnDisappear()
        release.signal()
        await createTask.value

        #expect(refreshCount == 1)
        #expect(applyCount == 0)
        #expect(closeCount == 0)
    }

    /// 核对仓库设置写回等待真实写盘结局（前序写失败级联取消返回可重试失败），且写入签名密钥与格式具备事务原子性。
    @Test("仓库签名配置等待真实写盘结局并保证两项写入原子性")
    func repositoryApplyCreatedSigningKeyWaitsForRealWriteAndAvoidsTornConfig() async throws {
        let root = try FileViewsTests.temporaryDirectory()

        defer {
            try? FileManager.default.removeItem(at: root)
        }

        let repoURL = root.appending(path: "repo")
        try FileManager.default.createDirectory(at: repoURL, withIntermediateDirectories: true)
        let location = RepositoryLocation.local(path: repoURL.path)
        let baseRunner = try await FileViewsTests.initializeRepository(at: location)

        let newKey = Self.sampleKey(
            fingerprint: "66778899AABBCCDDEEFF00112233445566778899",
            signer: "Atomic User <atomic@example.invalid>"
        )

        // 1. 前序写操作失败导致排队的签名写入被级联取消时，必须返回 `.notApplied(..., canRetry: true)`。
        try await Self.verifyCascadeCancelReturnsNotApplied(
            key: newKey,
            location: location,
            runner: baseRunner
        )

        // 2. 第二项 `gpg.format` 写入失败时自动回滚，不得残留新指纹与旧 `ssh` 格式的撕裂配置。
        try await Self.verifyFormatFailureRollsBackAndRetryApplies(
            key: newKey,
            location: location,
            root: root,
            baseRunner: baseRunner
        )
    }
}

// MARK: - Concurrency Helpers

extension SigningKeyCreationTests {
    /// 构造指向隔离全局配置文件的本机 `GitRunner`。
    private static func isolatedGlobalConfigRunner(
        in directory: URL,
        configFile: URL,
        executablePath: String? = nil
    ) -> GitRunner {
        let environment = ProcessEnvironment.inherit.updating([
            "GIT_CONFIG_GLOBAL": configFile.path,
            "GIT_CONFIG_SYSTEM": "/dev/null",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_PARAMETERS": nil,
            "GIT_CONFIG_COUNT": nil,
        ])

        if let executablePath {
            return GitRunner(
                location: .local(path: directory.path),
                executablePath: executablePath,
                environment: environment
            )
        }

        return GitRunner(location: .local(path: directory.path), environment: environment)
    }

    /// 写入拦截 `KEY_B` 写入并侦测在途读盘的测试用 `git` 包装脚本。
    private static func writeInFlightKeyBGitWrapper(
        in directory: URL,
        writeGate: ProcessGate,
        readMarker: URL
    ) throws -> URL {
        let inFlightFlag = directory.appending(path: "inflight-active")
        let releasePipe = directory.appending(path: "gate-release")
        let gitScript = directory.appending(path: "inflight-git")

        let scriptSource = """
            #!/bin/sh
            set -eu
            is_write_key_b=0
            is_read=0
            for arg in "$@"; do
                if [ "$arg" = "KEY_B" ]; then is_write_key_b=1; fi
                if [ "$arg" = "--get-regexp" ]; then is_read=1; fi
            done
            if [ "$is_write_key_b" = "1" ] && \(writeGate.armed) && \(writeGate.claim); then
                touch \(GitRunner.shellQuoted(inFlightFlag.path))
                \(writeGate.hold)
                rm -f \(GitRunner.shellQuoted(inFlightFlag.path))
            fi
            if [ "$is_read" = "1" ] && [ -e \(GitRunner.shellQuoted(inFlightFlag.path)) ]; then
                touch \(GitRunner.shellQuoted(readMarker.path))
                printf '\\n' > \(GitRunner.shellQuoted(releasePipe.path))
            fi
            exec /usr/bin/git "$@"
            """

        try Data(scriptSource.utf8).write(to: gitScript)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: gitScript.path)
        return gitScript
    }

    /// 核对 `UserProfileEditor.FormState` 在取消刷新与取消应用新建密钥时保留既有状态与草稿。
    private static func verifyUserProfileEditorCancellation(
        fixture: CancellationTestFixture,
        expectedAvailability: LocalGPGAvailability
    ) async throws {
        let transport = TransportRuntime()
        transport.localSettings = LocalExecutionSettings(gitExecutable: fixture.isolatedProfileGit.path)
        let hosts = HostEngine(transport: transport)
        let profiles = UserProfilesStore(persistence: InMemoryPersistence())
        let draft = UserProfile(title: "Work", name: "Alice", email: "alice@example.invalid", signingKey: "KEEP_DRAFT")
        let profileForm = UserProfileEditor.FormState(profile: draft, profiles: profiles, originalProfile: nil)
        await profileForm.reloadSigningState(hosts: hosts)

        let profileInitialKeys = profileForm.keys
        let profileInitialAvailability = profileForm.gpgAvailability
        #expect(!profileInitialKeys.isEmpty)
        #expect(profileInitialAvailability == expectedAvailability)

        try fixture.listGate.arm()
        let cancelProfileReload = Task { await profileForm.reloadSigningState(hosts: hosts) }
        await fixture.listGate.arrival()
        cancelProfileReload.cancel()
        fixture.listGate.release()
        await cancelProfileReload.value

        #expect(profileForm.keys == profileInitialKeys)
        #expect(profileForm.gpgAvailability == profileInitialAvailability)

        let createdProfileKey = Self.sampleKey(
            fingerprint: "778899AABBCCDDEEFF00112233445566778899AA",
            signer: "New Profile Key <new@example.invalid>"
        )
        try fixture.configGate.arm()
        let cancelProfileApply = Task { await profileForm.applyCreatedGPGKey(createdProfileKey, hosts: hosts) }
        await fixture.configGate.arrival()
        cancelProfileApply.cancel()
        fixture.configGate.release()
        let cancelledProfileResult = await cancelProfileApply.value

        #expect(cancelledProfileResult != .applied)
        #expect(profileForm.keys == profileInitialKeys)
        #expect(profileForm.gpgAvailability == profileInitialAvailability)
        #expect(profileForm.profile.signingKey == "KEEP_DRAFT")
    }

    /// 核对前序写失败触发队列级联取消时，`applyCreatedSigningKey` 等待真实结局并返回可重试失败。
    private static func verifyCascadeCancelReturnsNotApplied(
        key: SigningKey,
        location: RepositoryLocation,
        runner: GitRunner
    ) async throws {
        struct SimulatedWriteFailure: Error { }

        let failSession = RepositorySession(
            makeRunner: { _ in runner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        defer { failSession.close() }

        failSession.display(location)
        failSession.refresh(full: true)
        await failSession.waitForRefresh()

        let failStarted = AsyncSignal()
        let releaseFail = AsyncSignal()
        let failQueued = failSession.performGit(
            { _, _ in
                failStarted.signal()
                await releaseFail.wait()
                throw SimulatedWriteFailure()
            },
            operation: .settings(.write),
            touchesWorkingCopy: false
        )
        #expect(failQueued)
        await failStarted.wait()

        let applyTask = Task {
            await RepositoryGeneralSettings.applyCreatedSigningKey(
                key,
                expectedRepository: location,
                session: failSession
            )
        }

        await until { failSession.activities.items.contains { $0.status == .waiting } }
        releaseFail.signal()
        let cascadeResult = await applyTask.value
        await until { failSession.engine.writeQueue.isIdle(location) }

        #expect(cascadeResult == .notApplied(reason: .repositoryNotWritable, canRetry: true))
        #expect(try await runner.repositorySettings().signingKey == nil)
    }

    /// 核对第二项 `gpg.format` 写入失败时自动回滚不留撕裂配置，恢复正常执行器重试后真实落盘返回 `.applied`。
    private static func verifyFormatFailureRollsBackAndRetryApplies(
        key: SigningKey,
        location: RepositoryLocation,
        root: URL,
        baseRunner: GitRunner
    ) async throws {
        _ = try await baseRunner.run(["config", "--local", "user.signingkey", "OLD_SSH_KEY"])
        _ = try await baseRunner.run(["config", "--local", "gpg.format", "ssh"])

        let failFormatGit = root.appending(path: "fail-format-git")
        let failFormatScript = """
            #!/bin/sh
            set -eu
            for arg in "$@"; do
                if [ "$arg" = "gpg.format" ]; then
                    printf 'simulated gpg.format failure\\n' >&2
                    exit 2
                fi
            done
            exec /usr/bin/git "$@"
            """
        try Data(failFormatScript.utf8).write(to: failFormatGit)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: failFormatGit.path)

        let failingRunner = GitRunner(
            location: location,
            executablePath: failFormatGit.path,
            environment: baseRunner.environment
        )
        let tornSession = RepositorySession(
            makeRunner: { _ in failingRunner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        defer { tornSession.close() }

        tornSession.display(location)
        tornSession.refresh(full: true)
        await tornSession.waitForRefresh()

        let tornResult = await RepositoryGeneralSettings.applyCreatedSigningKey(
            key,
            expectedRepository: location,
            session: tornSession
        )

        #expect(tornResult == .notApplied(reason: .repositoryNotWritable, canRetry: true))
        #expect(try await baseRunner.repositorySettings().signingKey == "OLD_SSH_KEY")
        #expect(try await Self.readLocalFormat(runner: baseRunner) == "ssh")

        let healthySession = RepositorySession(
            makeRunner: { _ in baseRunner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        defer { healthySession.close() }

        healthySession.display(location)
        healthySession.refresh(full: true)
        await healthySession.waitForRefresh()

        let appliedResult = await RepositoryGeneralSettings.applyCreatedSigningKey(
            key,
            expectedRepository: location,
            session: healthySession
        )

        #expect(appliedResult == .applied)
        #expect(try await baseRunner.repositorySettings().signingKey == key.value)
        #expect(try await Self.readLocalFormat(runner: baseRunner) == SigningFormat.openpgp.rawValue)
    }

    /// 读取仓库本地配置的 `gpg.format`。
    private static func readLocalFormat(runner: GitRunner) async throws -> String {
        String(
            decoding: try await runner.run(["config", "--local", "--get", "gpg.format"]),
            as: UTF8.self
        ).trimmingCharacters(in: .whitespacesAndNewlines)
    }
}

// MARK: - CancellationTestFixture

/// 隔离测试取消交错的三闸门夹具：分别阻断密钥列举、版本探测与配置读取。
@MainActor
private struct CancellationTestFixture {
    /// 临时根目录。
    let directory: URL

    /// 模拟 GPG 的测试指纹。
    let fingerprint = "445566778899AABBCCDDEEFF0011223344556677"

    /// 拦住 `--list-secret-keys` 的进程闸门。
    let listGate: ProcessGate

    /// 拦住 `--version` 的进程闸门。
    let versionGate: ProcessGate

    /// 拦住 `--get-regexp` 配置读取的进程闸门。
    let configGate: ProcessGate

    /// 带闸门的模拟 `gpg` 脚本路径。
    let gatedGPG: URL

    /// 带隔离全局配置的 `git` 包装脚本（供 `HostEngine` 使用）。
    let isolatedProfileGit: URL

    /// 指向隔离全局配置文件的本机 `GitRunner`。
    let runner: GitRunner

    /// 创建全部闸门、模拟 `gpg`、`git` 包装脚本与隔离配置文件。
    init() throws {
        directory = try FileViewsTests.temporaryDirectory()

        let listGateDir = directory.appending(path: "list-gate")
        let versionGateDir = directory.appending(path: "version-gate")
        let configGateDir = directory.appending(path: "config-gate")
        try FileManager.default.createDirectory(at: listGateDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: versionGateDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: configGateDir, withIntermediateDirectories: true)

        listGate = try ProcessGate(in: listGateDir)
        versionGate = try ProcessGate(in: versionGateDir)
        configGate = try ProcessGate(in: configGateDir)

        gatedGPG = directory.appending(path: "cancel-gpg")
        let gpgScript = """
            #!/bin/sh
            set -eu
            if [ "${1:-}" = "--version" ]; then
                if \(versionGate.armed) && \(versionGate.claim); then
                    \(versionGate.hold)
                fi
                printf 'gpg (GnuPG) 2.4.5\\n'
                exit 0
            fi
            if \(listGate.armed) && \(listGate.claim); then
                \(listGate.hold)
            fi
            cat <<'EOF'
            sec:u:255:22:0011223344556677:1700000000:::u:::scESC:::+:::ed25519:::0:
            fpr:::::::::\(fingerprint):
            uid:u::::1700000000::AAAA::Cancel Test <cancel@example.invalid>::::::::::0:
            EOF
            """
        try Data(gpgScript.utf8).write(to: gatedGPG)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: gatedGPG.path)

        let gatedGit = directory.appending(path: "cancel-git")
        let gitScript = """
            #!/bin/sh
            set -eu
            for arg in "$@"; do
                if [ "$arg" = "--get-regexp" ]; then
                    if \(configGate.armed) && \(configGate.claim); then
                        \(configGate.hold)
                    fi
                    break
                fi
            done
            exec /usr/bin/git "$@"
            """
        try Data(gitScript.utf8).write(to: gatedGit)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: gatedGit.path)

        let configFile = directory.appending(path: "gitconfig")
        try Data("[gpg]\n\tprogram = \(gatedGPG.path)\n[user]\n\tsigningkey = KEY_A\n".utf8)
            .write(to: configFile)

        isolatedProfileGit = directory.appending(path: "profile-cancel-git")
        let profileGitScript = """
            #!/bin/sh
            set -eu
            export GIT_CONFIG_GLOBAL=\(GitRunner.shellQuoted(configFile.path))
            export GIT_CONFIG_SYSTEM=/dev/null
            export GIT_CONFIG_NOSYSTEM=1
            unset GIT_CONFIG_PARAMETERS GIT_CONFIG_COUNT
            exec \(GitRunner.shellQuoted(gatedGit.path)) "$@"
            """
        try Data(profileGitScript.utf8).write(to: isolatedProfileGit)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: isolatedProfileGit.path)

        runner = GitRunner(
            location: .local(path: directory.path),
            executablePath: gatedGit.path,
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
        listGate.release()
        versionGate.release()
        configGate.release()
        try? FileManager.default.removeItem(at: directory)
    }
}
