import Foundation
import Synchronization
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyDomain
@testable import SpookyMacAdapters

// MARK: - Recovery, Baseline & Normalization Tests

extension SigningKeyCreationTests {
    /// 核对结构化错误展示完全来自本地化键，不含任何外部进程原始输出文本。
    @Test("结构化 GPGKeyCreationError 仅展示本地化文案")
    func structuredErrorsDisplayLocalizedTextOnly() async {
        let cases: [(GPGKeyCreationError, String)] = [
            (.generationFailed(exitCode: 2), AppLocalization.text("signing.createGPGKey.error.generationFailed")),
            (.exportFailed(exitCode: 2), AppLocalization.text("signing.createGPGKey.error.exportFailed")),
            (.remoteUnavailable, AppLocalization.text("signing.createGPGKey.error.remoteUnavailable")),
            (
                .remoteGPGUnavailable(exitCode: 127),
                AppLocalization.text(
                    "signing.createGPGKey.error.remoteGPGUnavailable",
                    GnuPGVersion.minimum.description
                )
            ),
            (.remoteImportFailed(exitCode: 2), AppLocalization.text("signing.createGPGKey.error.remoteImportFailed")),
            (.remoteTrustFailed(exitCode: 3), AppLocalization.text("signing.createGPGKey.error.remoteTrustFailed")),
        ]

        for (error, expectedMessage) in cases {
            let form = CreateGPGKeyDialog.FormState(
                name: "Alice",
                email: "alice@example.invalid",
                repository: nil,
                operations: .local { _ in throw error },
                onCreated: { _ in .applied }
            )

            await form.runCreate { Issue.record("失败时不得关闭对话框") }
            #expect(form.errorMessage == expectedMessage)
        }
    }

    /// 核对 NFC 与 NFD 规范等价字符串按 UTF-8 原始字节严格区分口令一致性。
    @Test("口令按 UTF-8 原始字节比较区分 NFC 与 NFD")
    func passphraseMismatchOnDifferentUTF8Normalization() {
        let nfc = "caf\u{00E9}"
        let nfd = "cafe\u{0301}"

        #expect(
            CreateGPGKeyDialog.FormState.validate(
                name: "Alice",
                email: "alice@example.invalid",
                passphrase: nfc,
                confirmPassphrase: nfd
            ) == .passphraseMismatch
        )

        #expect(
            CreateGPGKeyDialog.FormState.validate(
                name: "Alice",
                email: "alice@example.invalid",
                passphrase: nfc,
                confirmPassphrase: nfc
            ) == nil
        )
    }

    /// 核对远端私钥已导入但信任度失败进入 `.trustFailed` 阶段：立即清空口令、展示已导提示、
    /// 重试仅调 `trustRemoteKey` 不重调 `importToRemote`、取消仍刷新本机且不改服务器配置。
    @Test("远端信任度失败清零口令、独立信任重试与取消收尾")
    func trustFailedRecoveryAndCancel() async throws {
        let remoteLocation = RepositoryLocation.remote(host: "devbox", path: "/srv/repo")
        let createdKey = Self.sampleKey(
            fingerprint: "ABCDEF0123456789ABCDEF0123456789AABBCCDD",
            signer: "Alice <alice@example.invalid>"
        )

        let importCalls = Mutex(0)
        let trustCalls = Mutex<[String]>([])
        let trustError = Mutex<(any Error)?>(nil)
        var appliedKeys: [SigningKey] = []
        var closeCount = 0

        let form = CreateGPGKeyDialog.FormState(
            name: "Alice",
            email: "alice@example.invalid",
            repository: remoteLocation,
            operations: .server(
                checkRemoteGPG: { GnuPGVersion(major: 2, minor: 4, patch: 5) },
                createLocalKey: { _ in createdKey },
                importToRemote: { _, _ in
                    importCalls.withLock { $0 += 1 }
                    throw GPGKeyCreationError.remoteTrustFailed(exitCode: 3)
                },
                trustRemoteKey: { fingerprint in
                    trustCalls.withLock { $0.append(fingerprint) }

                    if let error = trustError.withLock({ $0 }) {
                        throw error
                    }
                }
            ),
            onCreated: { key in
                appliedKeys.append(key)
                return .applied
            }
        )

        form.passphrase = "TrustSecret!1"
        form.confirmPassphrase = "TrustSecret!1"

        await form.runCreate { closeCount += 1 }

        // 1. 进入 `.trustFailed`：口令立即清零、主按钮切为 “重试配置信任度”、文案提示已导服务器与指纹末 8 位。
        #expect(
            form.phase
                == .trustFailed(
                    key: createdKey,
                    reason: AppLocalization.text("signing.createGPGKey.error.remoteTrustFailed"),
                    keyMissing: false
                )
        )
        #expect(form.passphrase.isEmpty)
        #expect(form.confirmPassphrase.isEmpty)
        #expect(form.isFormLocked)
        #expect(form.showsCancelButton)
        #expect(form.submitTitle == AppLocalization.text("signing.createGPGKey.retryTrust"))
        #expect(try #require(form.errorMessage).contains("AABBCCDD"))
        #expect(
            form.errorMessage
                == AppLocalization.text(
                    "signing.createGPGKey.error.trustFailed",
                    "AABBCCDD",
                    AppLocalization.text("signing.createGPGKey.error.remoteTrustFailed")
                )
        )
        #expect(appliedKeys.isEmpty)
        #expect(closeCount == 0)

        // 2. 点击重试信任度：仅调用 `trustRemoteKey`，绝不重调 `importToRemote`。
        await form.runRetryTrust(key: createdKey) { closeCount += 1 }

        #expect(importCalls.withLock { $0 } == 1)
        #expect(trustCalls.withLock { $0 } == [createdKey.fingerprint])
        #expect(appliedKeys == [createdKey])
        #expect(closeCount == 1)
    }

    /// 核对 `.trustFailed` 取消收尾（仅刷新本机不改服务器配置）以及远端私钥丢失时的单 “关闭” 按钮切换。
    @Test("远端信任度失败取消收尾与远端删钥降级关闭")
    func trustFailedCancelAndMissingKey() async {
        let remoteLocation = RepositoryLocation.remote(host: "devbox", path: "/srv/repo")
        let createdKey = Self.sampleKey(
            fingerprint: "ABCDEF0123456789ABCDEF0123456789AABBCCDD",
            signer: "Alice <alice@example.invalid>"
        )

        // 1. 在 `.trustFailed` 下取消：回调 `onCancelAfterLocalCreate()` 且不调用 `onCreated`。
        var cancelRefreshCount = 0
        var cancelCloseCount = 0
        var cancelApplyCount = 0

        let cancelForm = CreateGPGKeyDialog.FormState(
            name: "Alice",
            email: "alice@example.invalid",
            repository: remoteLocation,
            operations: .server(
                checkRemoteGPG: { GnuPGVersion(major: 2, minor: 4, patch: 5) },
                createLocalKey: { _ in createdKey },
                importToRemote: { _, _ in throw GPGKeyCreationError.remoteTrustFailed(exitCode: 3) },
                trustRemoteKey: { _ in }
            ),
            onCreated: { _ in
                cancelApplyCount += 1
                return .applied
            },
            onCancelAfterLocalCreate: { cancelRefreshCount += 1 }
        )

        await cancelForm.runCreate { cancelCloseCount += 1 }
        cancelForm.cancel { cancelCloseCount += 1 }

        #expect(cancelRefreshCount == 1)
        #expect(cancelApplyCount == 0)
        #expect(cancelCloseCount == 1)

        // 2. 重试信任度发现远端私钥已丢失（`remoteImportFailed`）时切为单 “关闭” 按钮，不误报已导入服务器。
        var missingRefreshCount = 0
        let missingForm = CreateGPGKeyDialog.FormState(
            name: "Alice",
            email: "alice@example.invalid",
            repository: remoteLocation,
            operations: .server(
                checkRemoteGPG: { GnuPGVersion(major: 2, minor: 4, patch: 5) },
                createLocalKey: { _ in createdKey },
                importToRemote: { _, _ in throw GPGKeyCreationError.remoteTrustFailed(exitCode: 3) },
                trustRemoteKey: { _ in throw GPGKeyCreationError.remoteImportFailed(exitCode: 1) }
            ),
            onCreated: { _ in .applied },
            onCancelAfterLocalCreate: { missingRefreshCount += 1 }
        )

        await missingForm.runCreate { }
        await missingForm.runRetryTrust(key: createdKey) { }

        #expect(!missingForm.showsCancelButton)
        #expect(missingForm.submitTitle == AppLocalization.text("action.close"))
        #expect(
            missingForm.errorMessage
                == AppLocalization.text(
                    "signing.createGPGKey.error.importFailed",
                    "AABBCCDD",
                    AppLocalization.text("signing.createGPGKey.error.remoteImportFailed")
                )
        )

        var missingClosed = false
        missingForm.submit { missingClosed = true }
        #expect(missingClosed)
        #expect(missingRefreshCount == 1)
    }

    /// 核对 `GlobalGitConfigModel.selectCreatedGPGKey` 在 `reloadKeys()` 暂停期间遭遇手动切换或外部改写磁盘时，
    /// 返回 `.configurationChanged` 冲突并刷新内存为最新值，用户按新基准重试后才成功落盘。
    @Test("全局配置写回基准校验拦截并发手动切换与外部改写")
    func globalConfigBaselineRejectsManualAndExternalConcurrentEdits() async throws {
        let directory = try FileViewsTests.temporaryDirectory()

        defer {
            try? FileManager.default.removeItem(at: directory)
        }

        let gate = try ProcessGate(in: directory)

        defer {
            gate.release()
        }

        let newFingerprint = "99887766554433221100AABBCCDDEEFF00112233"
        let gatedGPG = try Self.writeGatedListingGPG(
            at: directory.appending(path: "gated-list-gpg"),
            gate: gate,
            fingerprint: newFingerprint
        )

        let configFile = directory.appending(path: "gitconfig")
        try Data("[gpg]\n\tprogram = \(gatedGPG.path)\n[user]\n\tsigningkey = KEY_A\n".utf8)
            .write(to: configFile)

        let runner = GitRunner(
            location: .local(path: directory.path),
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": configFile.path,
                "GIT_CONFIG_SYSTEM": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_PARAMETERS": nil,
                "GIT_CONFIG_COUNT": nil,
            ])
        )

        let model = GlobalGitConfigModel(config: GlobalGitConfig(runner: runner), gpgSearchPaths: [])
        await model.reload()

        let newKey = Self.sampleKey(fingerprint: newFingerprint, signer: "Global User <global@example.invalid>")

        // 1. 暂停期间手动切换全局 `user.signingkey` 为 `KEY_B`：拒绝静默覆盖，磁盘与内存保持 `KEY_B`。
        let baseline1 = model.captureSigningBaseline()
        try gate.arm()
        let manualTask = Task { await model.selectCreatedGPGKey(newKey, expectedBaseline: baseline1) }
        await gate.arrival()

        await model.write([(GlobalGitConfiguration.Key.signingKey, "KEY_B")])
        gate.release()

        let manualResult = await manualTask.value
        #expect(manualResult == .notApplied(reason: .configurationChanged, canRetry: true))
        #expect(try await GlobalGitConfig(runner: runner).read().signingKey == "KEY_B")
        #expect(model.configuration.signingKey == "KEY_B")

        // 2. 暂停期间外部进程改写磁盘全局 `user.signingkey` 为 `KEY_C`：拒绝静默覆盖并刷新内存为 `KEY_C`。
        let baseline2 = model.captureSigningBaseline()
        try gate.arm()
        let externalTask = Task { await model.selectCreatedGPGKey(newKey, expectedBaseline: baseline2) }
        await gate.arrival()

        try Data("[gpg]\n\tprogram = \(gatedGPG.path)\n[user]\n\tsigningkey = KEY_C\n".utf8)
            .write(to: configFile)
        gate.release()

        let externalResult = await externalTask.value
        #expect(externalResult == .notApplied(reason: .configurationChanged, canRetry: true))
        #expect(try await GlobalGitConfig(runner: runner).read().signingKey == "KEY_C")
        #expect(model.configuration.signingKey == "KEY_C")

        // 3. 以刷新后的最新配置 `KEY_C` 作为新确认基准重试应用：成功写入新密钥与 `gpg.format = openpgp`。
        let refreshedBaseline = model.captureSigningBaseline()
        let retryResult = await model.selectCreatedGPGKey(newKey, expectedBaseline: refreshedBaseline)

        #expect(retryResult == .applied)
        #expect(try await GlobalGitConfig(runner: runner).read().signingKey == newFingerprint)
        #expect(model.configuration.signingKey == newFingerprint)
        #expect(model.configuration.signingFormat == .openpgp)

        // 4. 配置文件损坏导致读异常时返回 `.writeFailed` 且可重试。
        try Data("[user\n\tsigningkey = broken\n".utf8).write(to: configFile)
        let brokenResult = await model.selectCreatedGPGKey(
            newKey,
            expectedBaseline: model.captureSigningBaseline()
        )
        #expect(brokenResult == .notApplied(reason: .writeFailed, canRetry: true))
    }

    /// 核对仓库设置、全局设置与身份档案三处入口在配置未应用时均停留 `.configApplyFailed` 停顿态，
    /// 清空口令、按 `canRetry` 控制重试或单 “关闭” 按钮且重试不重复生成密钥。
    @Test("配置应用被拒或冲突时穿透处置状态禁止直接关闭")
    func configApplyFailedHoldsDialogAcrossAllEntryPoints() async throws {
        let key = Self.sampleKey(
            fingerprint: "AABBCCDDEEFF00112233445566778899AABBCCDD",
            signer: "Repo User <repo@example.invalid>"
        )

        // 1. 仓库切换（不可重试）：停留停顿态、清零口令、仅展示单 “关闭” 按钮，点关闭触发刷新。
        let repoA = RepositoryLocation.local(path: "/tmp/spooky-repo-a")
        let repoB = RepositoryLocation.local(path: "/tmp/spooky-repo-b")
        let switchedSession = RepositorySession(engine: SpookyEngine(fileWatcher: NoopFileWatcher()))
        defer { switchedSession.close() }

        switchedSession.display(repoB)
        var switchedClosed = 0
        var switchedRefresh = 0

        let switchedForm = CreateGPGKeyDialog.FormState(
            name: "Alice",
            email: "alice@example.invalid",
            repository: repoA,
            operations: .local { _ in key },
            onCreated: { created in
                await RepositoryGeneralSettings.applyCreatedSigningKey(
                    created,
                    expectedRepository: repoA,
                    session: switchedSession
                )
            },
            onCancelAfterLocalCreate: { switchedRefresh += 1 }
        )

        switchedForm.passphrase = "MustClear!1"
        switchedForm.confirmPassphrase = "MustClear!1"

        await switchedForm.runCreate { switchedClosed += 1 }

        #expect(switchedClosed == 0)
        #expect(
            switchedForm.phase
                == .configApplyFailed(
                    key: key,
                    isImportedToRemote: false,
                    reason: .repositoryChanged,
                    canRetry: false
                )
        )
        #expect(switchedForm.passphrase.isEmpty)
        #expect(switchedForm.confirmPassphrase.isEmpty)
        #expect(!switchedForm.showsCancelButton)
        #expect(switchedForm.submitTitle == AppLocalization.text("action.close"))
        #expect(try #require(switchedForm.errorMessage).contains("AABBCCDD"))

        switchedForm.submit { switchedClosed += 1 }
        #expect(switchedClosed == 1)
        #expect(switchedRefresh == 1)
    }

    /// 核对仓库不可写、全局配置冲突与身份档案入口在配置未应用时停留停顿态并支持重试应用。
    @Test("可重试配置应用失败停留并仅重调 onCreated")
    func configApplyFailedRetryableFlows() async {
        let key = Self.sampleKey(
            fingerprint: "AABBCCDDEEFF00112233445566778899AABBCCDD",
            signer: "Repo User <repo@example.invalid>"
        )

        // 1. 仓库不可写（可重试，服务器场景）：首次被拒停留并清零口令，重试仅重调 `onCreated` 不重新生成或重传私钥。
        let remoteLocation = RepositoryLocation.remote(host: "devbox", path: "/srv/repo")
        let createCalls = Mutex(0)
        let importCalls = Mutex(0)
        let allowApply = Mutex(false)
        var serverClosed = 0

        let serverApplyForm = CreateGPGKeyDialog.FormState(
            name: "Alice",
            email: "alice@example.invalid",
            repository: remoteLocation,
            operations: .server(
                checkRemoteGPG: { GnuPGVersion(major: 2, minor: 4, patch: 5) },
                createLocalKey: { _ in
                    createCalls.withLock { $0 += 1 }
                    return key
                },
                importToRemote: { _, _ in
                    importCalls.withLock { $0 += 1 }
                },
                trustRemoteKey: { _ in }
            ),
            onCreated: { _ in
                allowApply.withLock { $0 }
                    ? .applied
                    : .notApplied(reason: .repositoryNotWritable, canRetry: true)
            }
        )

        serverApplyForm.passphrase = "MustClear!2"
        serverApplyForm.confirmPassphrase = "MustClear!2"

        await serverApplyForm.runCreate { serverClosed += 1 }

        #expect(serverClosed == 0)
        #expect(
            serverApplyForm.phase
                == .configApplyFailed(
                    key: key,
                    isImportedToRemote: true,
                    reason: .repositoryNotWritable,
                    canRetry: true
                )
        )
        #expect(serverApplyForm.passphrase.isEmpty)
        #expect(serverApplyForm.showsCancelButton)
        #expect(serverApplyForm.submitTitle == AppLocalization.text("signing.createGPGKey.retryApplyConfig"))

        allowApply.withLock { $0 = true }
        await serverApplyForm.runRetryApplyConfig(key: key, isImportedToRemote: true) { serverClosed += 1 }

        #expect(serverClosed == 1)
        #expect(createCalls.withLock { $0 } == 1)
        #expect(importCalls.withLock { $0 } == 1)

        // 2. 全局设置 / 身份档案入口：返回 `.notApplied` 停留提示，返回 `.applied` 正常关闭。
        var globalApplyAttempts = 0
        var globalClosed = 0

        let globalForm = CreateGPGKeyDialog.FormState(
            name: "Alice",
            email: "alice@example.invalid",
            repository: nil,
            operations: .local { _ in key },
            onCreated: { _ in
                globalApplyAttempts += 1
                return globalApplyAttempts == 1
                    ? .notApplied(reason: .configurationChanged, canRetry: true)
                    : .applied
            }
        )

        await globalForm.runCreate { globalClosed += 1 }
        #expect(globalClosed == 0)
        #expect(
            globalForm.phase
                == .configApplyFailed(
                    key: key,
                    isImportedToRemote: false,
                    reason: .configurationChanged,
                    canRetry: true
                )
        )

        await globalForm.runRetryApplyConfig(key: key, isImportedToRemote: false) { globalClosed += 1 }
        #expect(globalClosed == 1)
        #expect(globalApplyAttempts == 2)
    }

    /// 核对仅配置 `gpg.openpgp.program` 时，`GlobalGitConfiguration.effectiveGPGProgram`、
    /// `GlobalGitConfigModel` 与 `HostEngine.localConfiguredGPGProgram()` 全部读取该路径。
    @Test("全局配置与 HostEngine 统一按 effectiveGPGProgram 解析 gpg.openpgp.program")
    func hostEngineAndGlobalModelConsumeEffectiveGPGProgram() async throws {
        let directory = try FileViewsTests.temporaryDirectory()

        defer {
            try? FileManager.default.removeItem(at: directory)
        }

        let configFile = directory.appending(path: "gitconfig")
        try Data("[gpg \"openpgp\"]\n\tprogram = /opt/openpgp/gpg\n".utf8).write(to: configFile)

        let runner = GitRunner(
            location: .local(path: directory.path),
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": configFile.path,
                "GIT_CONFIG_SYSTEM": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_PARAMETERS": nil,
                "GIT_CONFIG_COUNT": nil,
            ])
        )

        let config = try await GlobalGitConfig(runner: runner).read()
        #expect(config.gpgProgram == nil)
        #expect(config.gpgOpenpgpProgram == "/opt/openpgp/gpg")
        #expect(config.effectiveGPGProgram == "/opt/openpgp/gpg")

        let model = GlobalGitConfigModel(config: GlobalGitConfig(runner: runner), gpgSearchPaths: [])
        await model.reload()
        await model.reloadGPGAvailability()
        #expect(model.gpgAvailability == .invalidConfiguredProgram(program: "/opt/openpgp/gpg"))

        // 验证真实 `HostEngine.localConfiguredGPGProgram()` 通过隔离 git 包装器读出 `gpg.openpgp.program`。
        let gitWrapper = directory.appending(path: "isolated-git")
        let wrapperScript = """
            #!/bin/sh
            export GIT_CONFIG_GLOBAL=\(GitRunner.shellQuoted(configFile.path))
            export GIT_CONFIG_SYSTEM=/dev/null
            export GIT_CONFIG_NOSYSTEM=1
            unset GIT_CONFIG_PARAMETERS GIT_CONFIG_COUNT
            exec /usr/bin/git "$@"
            """
        try Data(wrapperScript.utf8).write(to: gitWrapper)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: gitWrapper.path)

        let transport = TransportRuntime()
        transport.localSettings = LocalExecutionSettings(gitExecutable: gitWrapper.path)
        let hosts = HostEngine(transport: transport)
        let resolved = await hosts.localConfiguredGPGProgram()
        #expect(resolved == "/opt/openpgp/gpg")
    }
}

// MARK: - Recovery Helpers

extension SigningKeyCreationTests {
    /// 写入带 `ProcessGate` 闸门、返回 2.4.5 版本及单把测试密钥的模拟 `gpg` 脚本。
    private static func writeGatedListingGPG(at url: URL, gate: ProcessGate, fingerprint: String) throws -> URL {
        let script = """
            #!/bin/sh
            set -eu
            if [ "${1:-}" = "--version" ]; then
                printf 'gpg (GnuPG) 2.4.5\\n'
                exit 0
            fi
            if \(gate.armed) && \(gate.claim); then
                \(gate.hold)
            fi
            cat <<'EOF'
            sec:u:255:22:CCDDEEFF00112233:1700000000:::u:::scESC:::+:::ed25519:::0:
            fpr:::::::::\(fingerprint):
            uid:u::::1700000000::AAAA::Global User <global@example.invalid>::::::::::0:
            EOF
            """

        try Data(script.utf8).write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
        return url
    }
}
