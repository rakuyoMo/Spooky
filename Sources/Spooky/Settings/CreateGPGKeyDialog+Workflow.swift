import Foundation
import SpookyDomain
import SpookyMacAdapters

// MARK: - Actions & Validation

extension CreateGPGKeyDialog.FormState {
    /// 按与 Rust 核心同源的规则校验姓名、邮箱、口令与确认口令（口令按 UTF-8 原始字节严格比较）。
    static func validate(
        name: String,
        email: String,
        passphrase: String,
        confirmPassphrase: String
    ) -> ValidationError? {
        if name.unicodeScalars.contains(where: { isControlScalar($0) || $0 == "<" || $0 == ">" }) {
            return .invalidNameCharacters
        }

        if trimWhitespace(name).isEmpty {
            return .emptyName
        }

        if email.unicodeScalars.contains(where: { isControlScalar($0) || $0 == "<" || $0 == ">" }) {
            return .invalidEmailFormat
        }

        let trimmedEmail = trimWhitespace(email)

        if trimmedEmail.isEmpty {
            return .emptyEmail
        }

        if trimmedEmail.unicodeScalars.contains(where: \.properties.isWhitespace) {
            return .invalidEmailFormat
        }

        let emailParts = trimmedEmail.split(separator: "@", omittingEmptySubsequences: false)

        if emailParts.count != 2 || emailParts[0].isEmpty || emailParts[1].isEmpty {
            return .invalidEmailFormat
        }

        if !passphrase.isEmpty {
            if passphrase.unicodeScalars.contains(where: isControlScalar) {
                return .invalidPassphraseCharacters
            }

            if trimWhitespace(passphrase) != passphrase {
                return .passphraseEdgeWhitespace
            }
        }

        // GnuPG 消费原始 UTF-8 字节，不能使用会折叠 NFC 与 NFD 的 Unicode 规范等价比较。
        if !passphrase.utf8.elementsEqual(confirmPassphrase.utf8) {
            return .passphraseMismatch
        }

        return nil
    }

    /// 字段变化时清空上一次提交失败提示。
    func clearSubmissionError() {
        submissionError = nil
    }

    /// 按当前阶段触发创建、重试导入、重试信任度配置、重试应用配置或关闭。
    ///
    /// - Parameter close: 完成后关闭对话框的回调。
    func submit(close: @escaping () -> Void) {
        guard !isSubmitting else {
            return
        }

        switch phase {
        case .importFailed(let key, _):
            activeTask = Task { [weak self] in
                await self?.runRetryImport(key: key, close: close)
            }

        case .trustFailed(let key, _, let keyMissing):
            if keyMissing {
                cancel(close: close)
            } else {
                activeTask = Task { [weak self] in
                    await self?.runRetryTrust(key: key, close: close)
                }
            }

        case .configApplyFailed(let key, let isImportedToRemote, _, let canRetry):
            if canRetry {
                activeTask = Task { [weak self] in
                    await self?.runRetryApplyConfig(
                        key: key,
                        isImportedToRemote: isImportedToRemote,
                        close: close
                    )
                }
            } else {
                cancel(close: close)
            }

        case .editing:
            guard validationError == nil else {
                return
            }

            activeTask = Task { [weak self] in
                await self?.runCreate(close: close)
            }

        case .generating, .importing, .trusting, .applyingConfig:
            break
        }
    }

    /// 取消或收尾关闭对话框：立即清空内存口令；若本机已生成密钥则确保刷新本机列表而不改写目标配置。
    ///
    /// - Parameter close: 关闭对话框的回调。
    func cancel(close: () -> Void) {
        if !didFinish {
            finishCancelled()
        } else {
            clearSecrets()
        }

        close()
    }

    /// 视图消失时兜底取消在途任务并擦除内存中的口令。
    func cleanupOnDisappear() {
        guard !didFinish else {
            clearSecrets()
            return
        }

        finishCancelled()
    }

    /// 清空内存中的口令与确认口令字段。
    func clearSecrets() {
        passphrase = ""
        confirmPassphrase = ""
    }

    /// 执行三阶段（本机为单阶段）创建流程，供界面任务与无窗单元测试直接 `await`。
    func runCreate(close: @escaping () -> Void) async {
        guard phase == .editing, validationError == nil else {
            return
        }

        submissionError = nil
        phase = .generating

        let request = CreateGPGKeyRequest(
            name: Self.trimWhitespace(name),
            email: Self.trimWhitespace(email),
            passphrase: passphrase,
            algorithm: algorithm,
            expiration: expiration
        )

        // 阶段 1：服务器仓库先校验远端 GPG 可用性与最低版本，失败直接拦下，不在本机生成多余密钥。
        if operations.isServer {
            do {
                guard let checkRemote = operations.checkRemoteGPG else {
                    throw GPGKeyCreationError.remoteUnavailable
                }

                _ = try await checkRemote()
            } catch {
                handlePreOrCreateFailure(error)
                return
            }
        }

        guard !didFinish else {
            return
        }

        // 阶段 2：在本机钥匙环中以纯内存批处理方式生成 GPG 签名密钥。
        let createdKey: SigningKey

        do {
            createdKey = try await operations.createLocalKey(request)
        } catch {
            handlePreOrCreateFailure(error)
            return
        }

        guard !didFinish, !Task.isCancelled else {
            notifyCancelAfterLocalCreateIfNeeded()
            return
        }

        guard operations.isServer else {
            await applyCreatedKey(key: createdKey, isImportedToRemote: false, close: close)
            return
        }

        // 阶段 3：本机导出私钥并导入服务器及配置信任度。
        await runImportStage(key: createdKey, passphrase: request.passphrase, close: close)
    }

    /// 在导入失败后直接复用已生成的指纹与内存口令重试导入服务器，绝不重复生成新密钥。
    func runRetryImport(key: SigningKey, close: @escaping () -> Void) async {
        guard case .importFailed = phase else {
            return
        }

        await runImportStage(key: key, passphrase: passphrase, close: close)
    }

    /// 在远端私钥已导入但信任度配置失败后，仅重调远端信任度配置，绝不重新导出或重传私钥。
    func runRetryTrust(key: SigningKey, close: @escaping () -> Void) async {
        guard case .trustFailed(_, _, let keyMissing) = phase, !keyMissing else {
            return
        }

        clearSecrets()
        phase = .trusting

        do {
            guard let trustRemoteKey = operations.trustRemoteKey else {
                throw GPGKeyCreationError.remoteUnavailable
            }

            try await trustRemoteKey(key.fingerprint)
        } catch {
            guard !didFinish else {
                return
            }

            let isKeyMissing = isRemoteImportFailed(error)
            phase = .trustFailed(
                key: key,
                reason: Self.localizedMessage(for: error, repository: repository),
                keyMissing: isKeyMissing
            )
            return
        }

        guard !didFinish, !Task.isCancelled else {
            notifyCancelAfterLocalCreateIfNeeded()
            return
        }

        await applyCreatedKey(key: key, isImportedToRemote: true, close: close)
    }

    /// 在目标配置应用失败且可重试时，仅重调配置应用回调，绝不重新生成密钥或重传私钥。
    func runRetryApplyConfig(
        key: SigningKey,
        isImportedToRemote: Bool,
        close: @escaping () -> Void
    ) async {
        guard case .configApplyFailed(_, _, _, true) = phase else {
            return
        }

        await applyCreatedKey(key: key, isImportedToRemote: isImportedToRemote, close: close)
    }
}

// MARK: - Private Helpers

extension CreateGPGKeyDialog.FormState {
    /// 错误区展示的校验错误：未填写姓名或邮箱时仅禁用主按钮，格式错误与口令冲突立即提示。
    var displayedValidationError: ValidationError? {
        switch validationError {
        case .emptyName, .emptyEmail, nil:
            nil

        case let error:
            error
        }
    }

    /// 是否已在本机生成密钥但尚未以 `.applied` 完成收尾。
    private var hasPendingLocalKey: Bool {
        switch phase {
        case .importing, .trusting, .applyingConfig, .importFailed, .trustFailed, .configApplyFailed:
            true

        case .editing, .generating:
            false
        }
    }

    /// 判断 Unicode 标量是否属于控制字符（对齐 Rust `char::is_control` 的 `Cc` 分类）。
    private static func isControlScalar(_ scalar: Unicode.Scalar) -> Bool {
        scalar.properties.generalCategory == .control
    }

    /// 去除字符串首尾的全部 Unicode 空白字符（对齐 Rust `str::trim`）。
    private static func trimWhitespace(_ text: String) -> String {
        let scalars = text.unicodeScalars

        guard let start = scalars.firstIndex(where: { !$0.properties.isWhitespace }) else {
            return ""
        }

        var end = scalars.endIndex

        while end > start {
            let previous = scalars.index(before: end)

            if !scalars[previous].properties.isWhitespace {
                break
            }

            end = previous
        }

        return String(scalars[start ..< end])
    }

    /// 将底层结构化错误映射为用户可读的本地化错误文案（全部来自本地化键，不透传外部原始输出）。
    private static func localizedMessage(for error: any Error, repository: RepositoryLocation?) -> String {
        guard let gpgError = error as? GPGKeyCreationError else {
            return AppFailure(error: error, opening: false, location: repository, writing: true).message
        }

        return localizedGPGErrorMessage(gpgError)
    }

    /// 将 ``GPGKeyCreationError`` 的各分支映射为本地化文案。
    private static func localizedGPGErrorMessage(_ error: GPGKeyCreationError) -> String {
        let minimum = GnuPGVersion.minimum.description

        switch error {
        case .invalidInput(let kind):
            return localizedInputErrorMessage(kind)

        case .localGPGNotFound:
            return AppLocalization.text("signing.createGPGKey.unavailable.notFound", minimum)

        case .invalidConfiguredLocalGPG(let program):
            return AppLocalization.text(
                "signing.createGPGKey.unavailable.invalidProgram",
                HomePath.abbreviated(program),
                minimum
            )

        case .localGPGOutdated(let program, let version):
            return AppLocalization.text(
                "signing.createGPGKey.unavailable.outdated",
                HomePath.abbreviated(program),
                version.description,
                minimum
            )

        case .generationFailed:
            return AppLocalization.text("signing.createGPGKey.error.generationFailed")

        case .exportFailed:
            return AppLocalization.text("signing.createGPGKey.error.exportFailed")

        case .remoteUnavailable:
            return AppLocalization.text("signing.createGPGKey.error.remoteUnavailable")

        case .remoteGPGUnavailable:
            return AppLocalization.text("signing.createGPGKey.error.remoteGPGUnavailable", minimum)

        case .remoteGPGOutdated(let version):
            return AppLocalization.text(
                "signing.createGPGKey.error.remoteGPGOutdated",
                version.description,
                minimum
            )

        case .remoteImportFailed:
            return AppLocalization.text("signing.createGPGKey.error.remoteImportFailed")

        case .remoteTrustFailed:
            return AppLocalization.text("signing.createGPGKey.error.remoteTrustFailed")

        case .cancelled:
            return AppLocalization.text("signing.createGPGKey.error.cancelled")
        }
    }

    /// 将 Rust 输入校验细分原因映射为本地化文案。
    private static func localizedInputErrorMessage(_ kind: GPGInputErrorKind) -> String {
        switch kind {
        case .emptyName:
            ValidationError.emptyName.localizedMessage

        case .invalidNameCharacters:
            ValidationError.invalidNameCharacters.localizedMessage

        case .emptyEmail:
            ValidationError.emptyEmail.localizedMessage

        case .invalidEmailFormat:
            ValidationError.invalidEmailFormat.localizedMessage

        case .invalidPassphraseCharacters:
            ValidationError.invalidPassphraseCharacters.localizedMessage

        case .passphraseEdgeWhitespace:
            ValidationError.passphraseEdgeWhitespace.localizedMessage

        case .invalidFingerprint:
            AppLocalization.text("signing.createGPGKey.error.invalidFingerprint")
        }
    }

    /// 执行服务器导入阶段：区分导入失败（保留口令重试导入）与信任度失败（立即清零口令仅重试信任度）。
    private func runImportStage(
        key: SigningKey,
        passphrase currentPassphrase: String,
        close: @escaping () -> Void
    ) async {
        phase = .importing

        do {
            guard let importToRemote = operations.importToRemote else {
                throw GPGKeyCreationError.remoteUnavailable
            }

            try await importToRemote(key.fingerprint, currentPassphrase)
        } catch {
            guard !didFinish else {
                return
            }

            let reason = Self.localizedMessage(for: error, repository: repository)

            if case GPGKeyCreationError.remoteTrustFailed = error {
                clearSecrets()
                phase = .trustFailed(key: key, reason: reason, keyMissing: false)
            } else {
                phase = .importFailed(key: key, reason: reason)
            }

            return
        }

        guard !didFinish, !Task.isCancelled else {
            notifyCancelAfterLocalCreateIfNeeded()
            return
        }

        await applyCreatedKey(key: key, isImportedToRemote: true, close: close)
    }

    /// 应用目标签名配置：先清零内存口令，仅在返回 `.applied` 时关闭对话框，否则停留在配置应用失败态。
    private func applyCreatedKey(
        key: SigningKey,
        isImportedToRemote: Bool,
        close: @escaping () -> Void
    ) async {
        clearSecrets()
        phase = .applyingConfig

        let result = await onCreated(key)

        guard !didFinish, !Task.isCancelled else {
            notifyCancelAfterLocalCreateIfNeeded()
            return
        }

        switch result {
        case .applied:
            pendingCancelAfterLocalCreate = nil
            didFinish = true
            activeTask = nil
            close()

        case .notApplied(let reason, let canRetry):
            activeTask = nil
            phase = .configApplyFailed(
                key: key,
                isImportedToRemote: isImportedToRemote,
                reason: reason,
                canRetry: canRetry
            )
        }
    }

    /// 统一取消收尾：置位完成标志、取消在途任务、清空内存口令，并在本机已落盘密钥时触发一次本机列表刷新。
    private func finishCancelled() {
        let shouldRefreshLocal = hasPendingLocalKey

        activeTask?.cancel()
        activeTask = nil
        didFinish = true
        clearSecrets()

        if shouldRefreshLocal {
            notifyCancelAfterLocalCreateIfNeeded()
        }
    }

    /// 最多触发一次本机密钥刷新回调，避免取消收尾与生成尾声返回重复刷新。
    private func notifyCancelAfterLocalCreateIfNeeded() {
        guard let callback = pendingCancelAfterLocalCreate else {
            return
        }

        pendingCancelAfterLocalCreate = nil
        callback()
    }

    /// 处理阶段 1 预检或阶段 2 本机生成失败：恢复编辑态并显示本地化错误说明。
    private func handlePreOrCreateFailure(_ error: any Error) {
        guard !didFinish else {
            return
        }

        phase = .editing

        if isCancellation(error) {
            return
        }

        submissionError = Self.localizedMessage(for: error, repository: repository)
    }

    /// 判断错误是否为协作取消。
    private func isCancellation(_ error: any Error) -> Bool {
        if error is CancellationError {
            return true
        }

        if case GPGKeyCreationError.cancelled = error {
            return true
        }

        return false
    }

    /// 判断错误是否为远端导入或远端私钥缺失失败。
    private func isRemoteImportFailed(_ error: any Error) -> Bool {
        if case GPGKeyCreationError.remoteImportFailed = error {
            return true
        }

        return false
    }
}
