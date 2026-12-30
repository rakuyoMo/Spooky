import AppKit
import Foundation
import SwiftUI
import Synchronization
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyDomain
@testable import SpookyMacAdapters

// MARK: - SigningKeyCreationTests

/// 无窗覆盖签名密钥菜单动作项、新建 GPG 密钥表单校验、本机与服务器全流程、失败重试 / 取消清零、
/// 代次隔离及仓库切换防护，不触碰宿主 `~/.gnupg` 且不使用任何延时断言。
@MainActor
struct SigningKeyCreationTests {
    /// 验证置灰态 “新建 GPG 密钥…” 在不同不可用原因下始终保留包含最低版本的工具提示（即使关闭了 `showsToolTips`）。
    @Test("SigningKeyPopUp 置灰态菜单结构与原因提示")
    func signingKeyPopUpDisabledToolTips() throws {
        let keyA = Self.sampleKey(
            fingerprint: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            signer: "Alice <a@example.invalid>"
        )
        let unavailableStates: [(LocalGPGAvailability, String)] = [
            (.notFound, GnuPGVersion.minimum.description),
            (.invalidConfiguredProgram(program: "/custom/bad-gpg"), "/custom/bad-gpg"),
            (
                .outdated(program: "/opt/old/gpg", version: GnuPGVersion(major: 2, minor: 0, patch: 30)),
                "2.0.30"
            ),
        ]

        for (state, expectedFragment) in unavailableStates {
            let entries = SigningKeyPopUp.entries(
                keys: [keyA],
                unknown: "DEAD0000BEEF1111",
                showsToolTips: false,
                gpgAvailability: state
            )

            #expect(entries.count == 5)

            guard
                case .key(_, _, let keyTip) = entries[0],
                case .unknown(_, _, let unknownTip) = entries[1],
                case .none = entries[2],
                case .separator = entries[3],
                case .createGPGKey(let title, let isEnabled, let tip) = entries[4]
            else {
                Issue.record("菜单条目顺序应为 key → unknown → none → separator → createGPGKey")
                return
            }

            #expect(keyTip == nil)
            #expect(unknownTip == nil)
            #expect(title == AppLocalization.text("signing.createGPGKey.menu"))
            #expect(!isEnabled)

            let resolvedTip = try #require(tip)
            #expect(resolvedTip.contains(expectedFragment))
            #expect(resolvedTip.contains(GnuPGVersion.minimum.description))
        }
    }

    /// 验证 `SigningKeyPopUp` 与 `NSMenu.items` 严格 1:1 对齐、点击动作项恢复原选区并经 `MenuAction.afterDismissal` 回调。
    @Test("SigningKeyPopUp 分隔线对齐、点击动作项不改选区与延后回调")
    func signingKeyPopUpActionRestoresSelection() throws {
        let keyA = Self.sampleKey(
            fingerprint: "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
            signer: "Alice <a@example.invalid>"
        )
        let keyB = Self.sampleKey(
            fingerprint: "BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB",
            signer: "Bob <b@example.invalid>"
        )
        let button = NSPopUpButton(frame: .zero, pullsDown: false)
        let coordinator = SigningKeyPopUp.Coordinator()
        var currentSelection: String? = keyA.value
        let binding = Binding<String?>(get: { currentSelection }, set: { currentSelection = $0 })
        var createCallbackCount = 0

        let availableEntries = SigningKeyPopUp.entries(
            keys: [keyA, keyB],
            unknown: "DEADBEEF12345678",
            showsToolTips: true,
            gpgAvailability: .available(
                program: "/opt/homebrew/bin/gpg",
                version: GnuPGVersion(major: 2, minor: 4, patch: 5)
            )
        )

        SigningKeyPopUp.synchronize(
            button: button,
            coordinator: coordinator,
            entries: availableEntries,
            selection: binding
        ) {
            createCallbackCount += 1
        }

        let menuItems = try #require(button.menu?.items)

        #expect(menuItems.count == availableEntries.count)
        #expect(!menuItems[2].isEnabled)
        #expect(menuItems[4].isSeparatorItem)
        #expect(menuItems[5].isEnabled)
        #expect(menuItems[5].toolTip == nil)
        #expect(button.indexOfSelectedItem == 0)
        #expect(button.toolTip == keyA.value)

        // 点击启用态动作项：绑定保持原值、按钮立即恢复原索引与提示、仅在退出 `.eventTracking` 后执行回调。
        button.selectItem(at: 5)
        coordinator.choose(button)

        #expect(currentSelection == keyA.value)
        #expect(button.indexOfSelectedItem == 0)
        #expect(button.toolTip == keyA.value)

        Self.runMainRunLoopOnce(in: .eventTracking)
        #expect(createCallbackCount == 0)

        Self.runMainRunLoopOnce(in: .default)
        #expect(createCallbackCount == 1)

        // 选中 “没有签名密钥” 不会与分隔线或动作项冲突。
        button.selectItem(at: 3)
        coordinator.choose(button)
        #expect(currentSelection == nil)
        #expect(button.indexOfSelectedItem == 3)

        // 置灰态动作项即使被强制触发也不会调用回调或修改选区。
        let disabledEntries = SigningKeyPopUp.entries(
            keys: [],
            unknown: nil,
            showsToolTips: true,
            gpgAvailability: .notFound
        )

        SigningKeyPopUp.synchronize(
            button: button,
            coordinator: coordinator,
            entries: disabledEntries,
            selection: binding
        ) {
            createCallbackCount += 1
        }

        let disabledItems = try #require(button.menu?.items)
        #expect(disabledItems.count == 3)
        #expect(disabledItems[1].isSeparatorItem)
        #expect(!disabledItems[2].isEnabled)
        #expect(disabledItems[2].toolTip != nil)

        button.selectItem(at: 2)
        coordinator.choose(button)
        Self.runMainRunLoopOnce(in: .default)
        #expect(currentSelection == nil)
        #expect(button.indexOfSelectedItem == 0)
        #expect(createCallbackCount == 1)
    }

    /// 全面核对 `CreateGPGKeyDialog.FormState` 的字段校验、GnuPG 批处理注入防护与口令规则。
    @Test("表单校验、批处理注入防护与口令规则")
    func formValidationAndInjectionDefense() {
        let form = Self.makeLocalForm(name: "", email: "")

        // 默认选项与空白态规则：空白必填项禁用提交但不立即弹出警告文案。
        #expect(form.algorithm == .rsa4096)
        #expect(form.expiration == .never)
        #expect(form.validationError == .emptyName)
        #expect(!form.canSubmit)
        #expect(form.errorMessage == nil)

        // 合法中英文输入与无口令通过校验。
        form.name = "  张三 Alice  "
        form.email = "  alice@example.invalid  "
        #expect(form.validationError == nil)
        #expect(form.canSubmit)
        #expect(form.errorMessage == nil)

        // 姓名中的换行、回车、NUL、制表符与尖括号注入一律拦截。
        for badName in ["Alice\n%commit", "Alice\rBob", "Alice\0Bob", "Alice\tBob", "Alice <x>", "Alice>"] {
            form.name = badName
            #expect(form.validationError == .invalidNameCharacters)
            #expect(!form.canSubmit)
            #expect(form.errorMessage != nil)
        }

        form.name = "Alice"

        // 邮箱格式错误与注入一律拦截。
        for badEmail in [
            "not-an-email",
            "@example.invalid",
            "alice@",
            "a@b@c.invalid",
            "a b@example.invalid",
            "a@example.invalid\nPassphrase: x",
            "<a@example.invalid>",
        ] {
            form.email = badEmail
            #expect(form.validationError == .invalidEmailFormat)
            #expect(!form.canSubmit)
            #expect(form.errorMessage != nil)
        }

        form.email = "alice@example.invalid"

        // 口令包含控制字符、首尾空白或确认不一致时一律拦截。
        for badPass in ["abc\ndef", "abc\rdef", "abc\0def", "abc\tdef"] {
            form.passphrase = badPass
            form.confirmPassphrase = badPass
            #expect(form.validationError == .invalidPassphraseCharacters)
            #expect(!form.canSubmit)
        }

        for edgePass in [" secret", "secret ", " "] {
            form.passphrase = edgePass
            form.confirmPassphrase = edgePass
            #expect(form.validationError == .passphraseEdgeWhitespace)
            #expect(!form.canSubmit)
        }

        form.passphrase = "ValidPass!1"
        form.confirmPassphrase = "Different!2"
        #expect(form.validationError == .passphraseMismatch)
        #expect(!form.canSubmit)
        #expect(form.errorMessage != nil)

        form.confirmPassphrase = "ValidPass!1"
        #expect(form.validationError == nil)
        #expect(form.canSubmit)
        #expect(form.errorMessage == nil)
    }
}

// MARK: - Create Flow Tests

extension SigningKeyCreationTests {
    /// 验证本机新建 GPG 密钥成功时的参数透传、口令清零与关闭行为，以及失败后保留编辑状态。
    @Test("本机新建 GPG 密钥成功与失败恢复")
    func localCreateFlowSuccessAndFailure() async throws {
        let expectedKey = Self.sampleKey(
            fingerprint: "1111222233334444555566667777888899990000",
            signer: "Alice <alice@example.invalid>"
        )

        let captured = Mutex<CreateGPGKeyRequest?>(nil)
        let shouldFail = Mutex(true)
        var createdKeys: [SigningKey] = []
        var closeCount = 0
        var cancelRefreshCount = 0

        let form = CreateGPGKeyDialog.FormState(
            name: "  Alice  ",
            email: "  alice@example.invalid  ",
            repository: nil,
            operations: .local { request in
                captured.withLock { $0 = request }

                if shouldFail.withLock({ $0 }) {
                    throw GPGKeyCreationError.generationFailed(exitCode: 2)
                }

                return expectedKey
            },
            onCreated: {
                createdKeys.append($0)
                return .applied
            },
            onCancelAfterLocalCreate: { cancelRefreshCount += 1 }
        )

        form.passphrase = "LocalPass123"
        form.confirmPassphrase = "LocalPass123"
        form.algorithm = .ed25519
        form.expiration = .twoYears

        // 首次失败：退回编辑态，表单未锁定，展示错误详情，不关闭且不回调 onCreated。
        await form.runCreate { closeCount += 1 }

        #expect(form.phase == .editing)
        #expect(!form.isFormLocked)
        #expect(form.errorMessage == AppLocalization.text("signing.createGPGKey.error.generationFailed"))
        #expect(createdKeys.isEmpty)
        #expect(closeCount == 0)

        // 修改字段清空提交错误，再次提交成功：清零内存口令、回调新密钥并关闭窗口。
        form.clearSubmissionError()
        #expect(form.errorMessage == nil)

        shouldFail.withLock { $0 = false }
        await form.runCreate { closeCount += 1 }

        let sent = try #require(captured.withLock { $0 })

        #expect(sent.name == "Alice")
        #expect(sent.email == "alice@example.invalid")
        #expect(sent.passphrase == "LocalPass123")
        #expect(sent.algorithm == .ed25519)
        #expect(sent.expiration == .twoYears)
        #expect(createdKeys == [expectedKey])
        #expect(closeCount == 1)
        #expect(cancelRefreshCount == 0)
        #expect(form.passphrase.isEmpty)
        #expect(form.confirmPassphrase.isEmpty)
    }

    /// 验证服务器预检失败直接拦下，绝不调用本机生成与远端导入。
    @Test("服务器预检失败直接拦截零本机生成")
    func serverPrecheckBlocksLocalCreate() async throws {
        let remoteLocation = RepositoryLocation.remote(host: "devbox", path: "/srv/repo")
        let createdKey = Self.sampleKey(
            fingerprint: "ABCDEF0123456789ABCDEF0123456789AABBCCDD",
            signer: "Alice <alice@example.invalid>"
        )

        let precheckCreateCalls = Mutex(0)
        let precheckImportCalls = Mutex(0)

        let precheckForm = CreateGPGKeyDialog.FormState(
            name: "Alice",
            email: "alice@example.invalid",
            repository: remoteLocation,
            operations: .server(
                checkRemoteGPG: {
                    throw GPGKeyCreationError.remoteGPGOutdated(version: GnuPGVersion(major: 2, minor: 0, patch: 22))
                },
                createLocalKey: { _ in
                    precheckCreateCalls.withLock { $0 += 1 }
                    return createdKey
                },
                importToRemote: { _, _ in
                    precheckImportCalls.withLock { $0 += 1 }
                },
                trustRemoteKey: { _ in }
            ),
            onCreated: { _ in
                Issue.record("预检失败时不得回调 onCreated")
                return .applied
            }
        )

        await precheckForm.runCreate { Issue.record("预检失败时不得关闭窗口") }

        #expect(precheckForm.phase == .editing)
        #expect(precheckCreateCalls.withLock { $0 } == 0)
        #expect(precheckImportCalls.withLock { $0 } == 0)
        #expect(try #require(precheckForm.errorMessage).contains("2.0.22"))
    }

    /// 验证服务器导入失败锁定表单并复用指纹与口令重试收敛。
    @Test("服务器导入失败锁定表单与重试收敛")
    func serverRetryImportConverges() async throws {
        let remoteLocation = RepositoryLocation.remote(host: "devbox", path: "/srv/repo")
        let createdKey = Self.sampleKey(
            fingerprint: "ABCDEF0123456789ABCDEF0123456789AABBCCDD",
            signer: "Alice <alice@example.invalid>"
        )

        let createCalls = Mutex(0)
        let importCalls = Mutex<[(String, String)]>([])
        let importResult = Mutex<Result<Void, any Error>>(
            .failure(GPGKeyCreationError.remoteImportFailed(exitCode: 2))
        )
        var createdKeys: [SigningKey] = []
        var closeCount = 0

        let retryForm = CreateGPGKeyDialog.FormState(
            name: "Alice",
            email: "alice@example.invalid",
            repository: remoteLocation,
            operations: .server(
                checkRemoteGPG: { GnuPGVersion(major: 2, minor: 4, patch: 5) },
                createLocalKey: { _ in
                    createCalls.withLock { $0 += 1 }
                    return createdKey
                },
                importToRemote: { fingerprint, passphrase in
                    importCalls.withLock { $0.append((fingerprint, passphrase)) }
                    try importResult.withLock { try $0.get() }
                },
                trustRemoteKey: { _ in }
            ),
            onCreated: {
                createdKeys.append($0)
                return .applied
            }
        )

        retryForm.passphrase = "ServerSecret!9"
        retryForm.confirmPassphrase = "ServerSecret!9"

        await retryForm.runCreate { closeCount += 1 }

        #expect(createCalls.withLock { $0 } == 1)
        #expect(retryForm.isFormLocked)
        #expect(retryForm.canSubmit)
        #expect(retryForm.submitTitle == AppLocalization.text("signing.createGPGKey.retryImport"))
        #expect(try #require(retryForm.errorMessage).contains("AABBCCDD"))
        #expect(
            try #require(retryForm.errorMessage).contains(
                AppLocalization.text("signing.createGPGKey.error.remoteImportFailed")
            )
        )
        #expect(retryForm.passphrase == "ServerSecret!9")
        #expect(createdKeys.isEmpty)
        #expect(closeCount == 0)

        // 重试导入：绝不重复生成新密钥，复用内存口令与指纹成功收敛并清零口令。
        importResult.withLock { $0 = .success(()) }
        await retryForm.runRetryImport(key: createdKey) { closeCount += 1 }

        let allImports = importCalls.withLock { $0 }

        #expect(createCalls.withLock { $0 } == 1)
        #expect(allImports.count == 2)
        #expect(allImports[0] == (createdKey.fingerprint, "ServerSecret!9"))
        #expect(allImports[1] == (createdKey.fingerprint, "ServerSecret!9"))
        #expect(createdKeys == [createdKey])
        #expect(closeCount == 1)
        #expect(retryForm.passphrase.isEmpty)
        #expect(retryForm.confirmPassphrase.isEmpty)
    }

    /// 验证服务器导入失败后取消关闭与窗口消失时的口令清零及仅刷新本机列表行为。
    @Test("服务器导入失败取消关闭、刷新本机列表与关窗清零")
    func serverImportFailureCancelAndCleanup() async {
        let remoteLocation = RepositoryLocation.remote(host: "devbox", path: "/srv/repo")
        let createdKey = Self.sampleKey(
            fingerprint: "ABCDEF0123456789ABCDEF0123456789AABBCCDD",
            signer: "Alice <alice@example.invalid>"
        )
        var createdCount = 0
        var refreshCount = 0
        var closeCount = 0

        let form = CreateGPGKeyDialog.FormState(
            name: "Alice",
            email: "alice@example.invalid",
            repository: remoteLocation,
            operations: .server(
                checkRemoteGPG: { GnuPGVersion(major: 2, minor: 4, patch: 5) },
                createLocalKey: { _ in createdKey },
                importToRemote: { _, _ in
                    throw GPGKeyCreationError.exportFailed(exitCode: 2)
                },
                trustRemoteKey: { _ in }
            ),
            onCreated: { _ in
                createdCount += 1
                return .applied
            },
            onCancelAfterLocalCreate: { refreshCount += 1 }
        )

        form.passphrase = "MustWipe!7"
        form.confirmPassphrase = "MustWipe!7"

        await form.runCreate { closeCount += 1 }

        #expect(form.isFormLocked)
        #expect(createdCount == 0)

        form.cancel { closeCount += 1 }

        #expect(refreshCount == 1)
        #expect(createdCount == 0)
        #expect(closeCount == 1)
        #expect(form.passphrase.isEmpty)
        #expect(form.confirmPassphrase.isEmpty)

        // 随后触发 `cleanupOnDisappear` 不得重复回调刷新。
        form.cleanupOnDisappear()
        #expect(refreshCount == 1)
    }

    /// 用确定性 `AsyncSignal` 栅栏核对服务器流程的 `.generating` 与 `.importing` 中间态及进度文案。
    @Test("服务器流程 .generating 与 .importing 中间阶段状态转换")
    func serverIntermediatePhaseTransitions() async {
        let remoteLocation = RepositoryLocation.remote(host: "devbox", path: "/srv/repo")
        let createdKey = Self.sampleKey(
            fingerprint: "ABCDEF0123456789ABCDEF0123456789AABBCCDD",
            signer: "Alice <alice@example.invalid>"
        )

        let generateEntered = AsyncSignal()
        let generateRelease = AsyncSignal()
        let importEntered = AsyncSignal()
        let importRelease = AsyncSignal()

        let form = CreateGPGKeyDialog.FormState(
            name: "Alice",
            email: "alice@example.invalid",
            repository: remoteLocation,
            operations: .server(
                checkRemoteGPG: { GnuPGVersion(major: 2, minor: 4, patch: 5) },
                createLocalKey: { _ in
                    generateEntered.signal()
                    await generateRelease.wait()
                    return createdKey
                },
                importToRemote: { _, _ in
                    importEntered.signal()
                    await importRelease.wait()
                },
                trustRemoteKey: { _ in }
            ),
            onCreated: { _ in .applied }
        )

        var closed = false
        let task = Task { await form.runCreate { closed = true } }

        // 等待进入 `.generating` 阶段并核对进度文案与锁定态。
        await generateEntered.wait()
        #expect(form.phase == .generating)
        #expect(form.isSubmitting)
        #expect(form.isFormLocked)
        #expect(!form.canSubmit)
        #expect(form.progressMessage == AppLocalization.text("signing.createGPGKey.progress.generating"))

        // 放行本机生成，等待进入 `.importing` 阶段并核对导入进度文案。
        generateRelease.signal()
        await importEntered.wait()
        #expect(form.phase == .importing)
        #expect(form.isSubmitting)
        #expect(form.isFormLocked)
        #expect(!form.canSubmit)
        #expect(form.progressMessage == AppLocalization.text("signing.createGPGKey.progress.importing"))

        // 放行导入，等待收尾关闭。
        importRelease.signal()
        await task.value
        #expect(closed)
    }
}

// MARK: - Integration & Isolation Tests

extension SigningKeyCreationTests {
    /// 验证 `GlobalGitConfigModel` 快速切换 `gpg.program` 时的确定性代次隔离与 `selectCreatedGPGKey` 写回。
    @Test("GlobalGitConfigModel 代次隔离与全局签名密钥写回")
    func globalConfigGenerationIsolationAndSelection() async throws {
        let directory = try FileViewsTests.temporaryDirectory()

        defer {
            try? FileManager.default.removeItem(at: directory)
        }

        let gate = try ProcessGate(in: directory)

        defer {
            gate.release()
        }

        let fingerprint = "99887766554433221100AABBCCDDEEFF00112233"
        let slowOutdatedGPG = try Self.writeGatedOutdatedGPG(at: directory.appending(path: "gpg-a"), gate: gate)
        let fastModernGPG = try Self.writeModernListingGPG(
            at: directory.appending(path: "gpg-b"),
            fingerprint: fingerprint
        )

        let configFile = directory.appending(path: "gitconfig")
        try Data("[gpg]\n\tprogram = \(slowOutdatedGPG.path)\n".utf8).write(to: configFile)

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

        // 触发对 A 的探测并让其停在闸门上，再切换全局 `gpg.program` 到 B 并完成新探测。
        try gate.arm()
        let staleProbe = Task { await model.reloadGPGAvailability() }
        await gate.arrival()

        await model.write([(GlobalGitConfiguration.Key.gpgProgram, fastModernGPG.path)])
        await model.reloadGPGAvailability()

        let expectedB = LocalGPGAvailability.available(
            program: fastModernGPG.path,
            version: GnuPGVersion(major: 2, minor: 4, patch: 5)
        )

        #expect(model.gpgAvailability == expectedB)

        // 放行迟到的旧探测 A：代次隔离必须丢弃 A 的过期结果，最终状态保持为 B。
        gate.release()
        await staleProbe.value
        #expect(model.gpgAvailability == expectedB)

        // 新建密钥后 `selectCreatedGPGKey` 刷新列表并同时写入全局 `user.signingkey` 与 `gpg.format = openpgp`。
        let newKey = Self.sampleKey(fingerprint: fingerprint, signer: "Global User <global@example.invalid>")
        let baseline = model.captureSigningBaseline()
        let applyResult = await model.selectCreatedGPGKey(newKey, expectedBaseline: baseline)

        #expect(applyResult == .applied)
        #expect(model.keys.contains(where: { $0.fingerprint == fingerprint }))
        #expect(model.configuration.signingKey == fingerprint)
        #expect(model.configuration.signingFormat == .openpgp)
    }

    /// 验证仓库设置写回前的仓库切换隔离与可写性门禁，以及身份档案空密钥选中保存。
    @Test("仓库切换隔离、可写门禁与身份档案空密钥选中保存")
    func repositorySwitchIsolationAndProfileSelection() async throws {
        let root = try FileViewsTests.temporaryDirectory()

        defer {
            try? FileManager.default.removeItem(at: root)
        }

        let repoA = root.appending(path: "repo-a")
        let repoB = root.appending(path: "repo-b")
        try FileManager.default.createDirectory(at: repoA, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: repoB, withIntermediateDirectories: true)

        let locationA = RepositoryLocation.local(path: repoA.path)
        let locationB = RepositoryLocation.local(path: repoB.path)
        let runnerA = try await FileViewsTests.initializeRepository(at: locationA)
        let runnerB = try await FileViewsTests.initializeRepository(at: locationB)
        let session = RepositorySession(
            makeRunner: { $0 == locationA ? runnerA : runnerB },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        defer { session.close() }

        let key = Self.sampleKey(
            fingerprint: "AABBCCDDEEFF00112233445566778899AABBCCDD",
            signer: "Repo User <repo@example.invalid>"
        )

        // 打开仓库 A 后切换到仓库 B：以 A 为目标的写回与远端预检 / 导入均须拒绝。
        session.display(locationA)
        session.refresh(full: true)
        await session.waitForRefresh()

        session.display(locationB)
        session.refresh(full: true)
        await session.waitForRefresh()

        #expect(
            await RepositoryGeneralSettings.applyCreatedSigningKey(key, expectedRepository: locationA, session: session)
                == .notApplied(reason: .repositoryChanged, canRetry: false)
        )

        let remoteCheckError = try await #require(throws: GPGKeyCreationError.self) {
            try await RepositoryGeneralSettings.checkRemoteGPG(expectedRepository: locationA, session: session)
        }
        #expect(remoteCheckError == .remoteUnavailable)

        let remoteImportError = try await #require(throws: GPGKeyCreationError.self) {
            try await RepositoryGeneralSettings.importLocalGPGKeyToRemote(
                fingerprint: key.fingerprint,
                passphrase: "",
                configuredLocalProgram: nil,
                expectedRepository: locationA,
                session: session
            )
        }
        #expect(remoteImportError == .remoteUnavailable)

        let remoteTrustError = try await #require(throws: GPGKeyCreationError.self) {
            try await RepositoryGeneralSettings.trustRemoteGPGKey(
                fingerprint: key.fingerprint,
                expectedRepository: locationA,
                session: session
            )
        }
        #expect(remoteTrustError == .remoteUnavailable)

        // 仓库不可写（例如远端断开连接）时拒绝写回并返回可重试处置结果。
        let disconnectedRemote = RepositoryLocation.remote(host: "devbox", path: "/srv/repo")
        let disconnectedSession = RepositorySession(engine: SpookyEngine(fileWatcher: NoopFileWatcher()))
        defer { disconnectedSession.close() }

        disconnectedSession.display(disconnectedRemote)
        disconnectedSession.connectionState = .unavailable
        #expect(!disconnectedSession.canWrite)
        #expect(
            await RepositoryGeneralSettings.applyCreatedSigningKey(
                key,
                expectedRepository: disconnectedRemote,
                session: disconnectedSession
            ) == .notApplied(reason: .repositoryNotWritable, canRetry: true)
        )

        // 仓库 B 可写且目标匹配时写入 `user.signingkey` 与 `gpg.format = openpgp`，返回 `.applied` 时已真实落盘。
        #expect(
            await RepositoryGeneralSettings.applyCreatedSigningKey(key, expectedRepository: locationB, session: session)
                == .applied
        )

        let settingsB = try await runnerB.repositorySettings()
        let settingsA = try await runnerA.repositorySettings()
        let formatB = String(
            decoding: try await runnerB.run(["config", "--local", "--get", "gpg.format"]),
            as: UTF8.self
        ).trimmingCharacters(in: .whitespacesAndNewlines)

        #expect(settingsB.signingKey == key.value)
        #expect(formatB == SigningFormat.openpgp.rawValue)
        #expect(settingsA.signingKey == nil)
    }

    /// 身份档案编辑框即使初始无已有密钥，选中新建密钥后保存也能完整落盘。
    @Test("身份档案编辑框空密钥选中新建密钥并保存")
    func userProfileSelectCreatedKeyAndSave() {
        let key = Self.sampleKey(
            fingerprint: "AABBCCDDEEFF00112233445566778899AABBCCDD",
            signer: "Alice <alice@example.invalid>"
        )
        let profiles = UserProfilesStore(persistence: InMemoryPersistence())
        let draft = UserProfile(title: "Work", name: "Alice", email: "alice@example.invalid")
        let profileForm = UserProfileEditor.FormState(profile: draft, profiles: profiles, originalProfile: nil)
        var savedProfile: UserProfile? = nil
        var closedProfile = false

        profileForm.profile.signingKey = key.value
        profileForm.submit(
            signingKey: profileForm.profile.signingKey,
            onSave: { savedProfile = try profiles.create($0) },
            close: { closedProfile = true }
        )

        #expect(closedProfile)
        #expect(savedProfile?.signingKey == key.value)
        #expect(profiles.items.first?.signingKey == key.value)
    }
}

// MARK: - Helpers

extension SigningKeyCreationTests {
    /// 构造测试用 OpenPGP 签名密钥。
    nonisolated static func sampleKey(fingerprint: String, signer: String) -> SigningKey {
        SigningKey(
            format: .openpgp,
            value: fingerprint,
            fingerprint: fingerprint,
            signer: signer,
            comment: nil
        )
    }

    /// 构造默认的本机表单状态。
    private static func makeLocalForm(name: String, email: String) -> CreateGPGKeyDialog.FormState {
        CreateGPGKeyDialog.FormState(
            name: name,
            email: email,
            repository: nil,
            operations: .local { _ in
                Self.sampleKey(
                    fingerprint: "00112233445566778899AABBCCDDEEFF00112233",
                    signer: "Test <test@example.invalid>"
                )
            },
            onCreated: { _ in .applied }
        )
    }

    /// 写入带 `ProcessGate` 闸门的过旧版本（2.0.30）模拟 `gpg` 脚本。
    private static func writeGatedOutdatedGPG(at url: URL, gate: ProcessGate) throws -> URL {
        let script = """
            #!/bin/sh
            set -eu
            if [ "${1:-}" = "--version" ]; then
                if \(gate.armed) && \(gate.claim); then
                    \(gate.hold)
                fi
                printf 'gpg (GnuPG) 2.0.30\\n'
                exit 0
            fi
            exit 0
            """

        try Data(script.utf8).write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
        return url
    }

    /// 写入返回 2.4.5 版本及单把测试密钥的模拟 `gpg` 脚本。
    static func writeModernListingGPG(at url: URL, fingerprint: String) throws -> URL {
        let script = """
            #!/bin/sh
            if [ "${1:-}" = "--version" ]; then
                printf 'gpg (GnuPG) 2.4.5\\n'
                exit 0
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

    /// 以指定模式驱动主 RunLoop 完成一轮队列处理后立即停止，不引入延时等待。
    private static func runMainRunLoopOnce(in mode: RunLoop.Mode) {
        let runLoop = CFRunLoopGetMain()
        let rawMode = mode.rawValue as CFString

        CFRunLoopPerformBlock(runLoop, rawMode) {
            CFRunLoopStop(runLoop)
        }

        CFRunLoopRunInMode(CFRunLoopMode(rawMode), .greatestFiniteMagnitude, false)
    }
}

// MARK: - AsyncSignal

/// 单次异步同步信号：同时兼容 “先发信号后等待” 与 “先等待后发信号”，避免并发测试竞态。
final class AsyncSignal: Sendable {
    /// 受互斥锁保护的触发标记与挂起等待者。
    private let state = Mutex<(signaled: Bool, waiter: CheckedContinuation<Void, Never>?)>((false, nil))

    /// 发送信号并唤醒已挂起的等待者。
    func signal() {
        let waiter = state.withLock { current -> CheckedContinuation<Void, Never>? in
            current.signaled = true
            let pending = current.waiter
            current.waiter = nil
            return pending
        }

        waiter?.resume()
    }

    /// 挂起直到信号触发；若信号已提前到达则立即返回。
    func wait() async {
        await withCheckedContinuation { continuation in
            let alreadySignaled = state.withLock { current -> Bool in
                if current.signaled {
                    return true
                }

                current.waiter = continuation
                return false
            }

            if alreadySignaled {
                continuation.resume()
            }
        }
    }
}
