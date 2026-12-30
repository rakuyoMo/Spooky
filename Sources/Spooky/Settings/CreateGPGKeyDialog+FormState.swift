import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters

// MARK: - CreateGPGKeyDialog.FormState

extension CreateGPGKeyDialog {
    /// 新建 GPG 签名密钥对话框的可观察表单状态，负责输入校验、多阶段状态流转、失败重试与口令生命周期清零。
    @MainActor
    @Observable
    final class FormState {
        /// 对话框所属的仓库；服务器仓库会在标题下显示带主机前缀的位置。
        let repository: RepositoryLocation?

        /// 提交人姓名输入。
        var name: String

        /// 提交人邮箱输入。
        var email: String

        /// 可选口令输入；留空表示无口令密钥。
        var passphrase = ""

        /// 确认口令输入。
        var confirmPassphrase = ""

        /// 密钥算法，默认为 RSA 4096。
        var algorithm = GPGKeyAlgorithm.rsa4096

        /// 密钥有效期，默认为永不过期。
        var expiration = GPGKeyExpiration.never

        /// 当前阶段状态。
        var phase = Phase.editing

        /// 最近一次提交或预检失败的本地化说明。
        var submissionError: String? = nil

        /// 异步操作实现。
        @ObservationIgnored
        let operations: Operations

        /// 密钥创建（及服务器导入）完成后的配置应用回调，返回显式写回处置结果。
        @ObservationIgnored
        let onCreated: @MainActor (SigningKey) async -> ApplyResult

        /// 本机已创建密钥但未完成配置应用而关闭时的刷新回调；触发一次后置空以保证最多通知一次。
        @ObservationIgnored
        var pendingCancelAfterLocalCreate: (@MainActor () -> Void)?

        /// 当前执行中的异步任务。
        @ObservationIgnored
        var activeTask: Task<Void, Never>? = nil

        /// 是否已完成收尾，防止重复关闭与重复触发回调。
        @ObservationIgnored
        var didFinish = false

        /// 目标是否为服务器仓库。
        var isServer: Bool {
            operations.isServer
        }

        /// 当前是否处于生成、导入、信任度配置或应用配置执行中。
        var isSubmitting: Bool {
            switch phase {
            case .generating, .importing, .trusting, .applyingConfig:
                true

            case .editing, .importFailed, .trustFailed, .configApplyFailed:
                false
            }
        }

        /// 表单输入字段是否锁定：仅编辑态允许改写字段。
        var isFormLocked: Bool {
            phase != .editing
        }

        /// 底栏是否展示取消按钮；不可重试的停顿态仅展示单个 “关闭” 主按钮。
        var showsCancelButton: Bool {
            switch phase {
            case .trustFailed(_, _, let keyMissing):
                !keyMissing

            case .configApplyFailed(_, _, _, let canRetry):
                canRetry

            case .editing, .generating, .importing, .trusting, .applyingConfig, .importFailed:
                true
            }
        }

        /// 主按钮标题：按当前失败阶段切换为对应重试动作或 “关闭”。
        var submitTitle: String {
            switch phase {
            case .importFailed:
                AppLocalization.text("signing.createGPGKey.retryImport")

            case .trusting:
                AppLocalization.text("signing.createGPGKey.retryTrust")

            case .trustFailed(_, _, let keyMissing):
                AppLocalization.text(keyMissing ? "action.close" : "signing.createGPGKey.retryTrust")

            case .configApplyFailed(_, _, _, let canRetry):
                AppLocalization.text(canRetry ? "signing.createGPGKey.retryApplyConfig" : "action.close")

            case .editing, .generating, .importing, .applyingConfig:
                AppLocalization.text("signing.createGPGKey.submit")
            }
        }

        /// 底栏左侧的进度文案；非执行阶段为 nil。
        var progressMessage: String? {
            switch phase {
            case .generating:
                AppLocalization.text("signing.createGPGKey.progress.generating")

            case .importing:
                AppLocalization.text("signing.createGPGKey.progress.importing")

            case .trusting:
                AppLocalization.text("signing.createGPGKey.progress.trusting")

            case .applyingConfig:
                AppLocalization.text("signing.createGPGKey.progress.applyingConfig")

            case .editing, .importFailed, .trustFailed, .configApplyFailed:
                nil
            }
        }

        /// 完整的表单合法性校验结果。
        var validationError: ValidationError? {
            Self.validate(
                name: name,
                email: email,
                passphrase: passphrase,
                confirmPassphrase: confirmPassphrase
            )
        }

        /// 主按钮是否可用：编辑态要求表单合法，各失败停顿态允许直接重试或关闭。
        var canSubmit: Bool {
            switch phase {
            case .editing:
                validationError == nil

            case .importFailed, .trustFailed, .configApplyFailed:
                true

            case .generating, .importing, .trusting, .applyingConfig:
                false
            }
        }

        /// 对话框错误区显示的最终文案。
        var errorMessage: String? {
            switch phase {
            case .importFailed(let key, let reason):
                return AppLocalization.text(
                    "signing.createGPGKey.error.importFailed",
                    String(key.fingerprint.suffix(8)),
                    reason
                )

            case .trustFailed(let key, let reason, let keyMissing):
                let localizationKey =
                    keyMissing
                        ? "signing.createGPGKey.error.importFailed"
                        : "signing.createGPGKey.error.trustFailed"

                return AppLocalization.text(
                    localizationKey,
                    String(key.fingerprint.suffix(8)),
                    reason
                )

            case .configApplyFailed(let key, let isImportedToRemote, let reason, _):
                let localizationKey =
                    isImportedToRemote
                        ? "signing.createGPGKey.error.configApplyFailedServer"
                        : "signing.createGPGKey.error.configApplyFailedLocal"

                return AppLocalization.text(
                    localizationKey,
                    String(key.fingerprint.suffix(8)),
                    reason.localizedMessage
                )

            case .editing, .generating, .importing, .trusting, .applyingConfig:
                break
            }

            if let displayed = displayedValidationError {
                return displayed.localizedMessage
            }

            return submissionError
        }

        /// 构造新建 GPG 密钥表单状态。
        ///
        /// - Parameters:
        ///   - name: 预填提交人姓名。
        ///   - email: 预填提交人邮箱。
        ///   - repository: 所属仓库位置；非仓库场景为 nil。
        ///   - operations: 本机生成与远端预检 / 导入 / 信任操作集合。
        ///   - onCreated: 密钥创建（含服务器导入）完成后的配置应用回调。
        ///   - onCancelAfterLocalCreate: 本机已创建密钥但未完成配置应用而关闭时的刷新回调。
        init(
            name: String,
            email: String,
            repository: RepositoryLocation?,
            operations: Operations,
            onCreated: @escaping @MainActor (SigningKey) async -> ApplyResult,
            onCancelAfterLocalCreate: @escaping @MainActor () -> Void = { }
        ) {
            self.name = name
            self.email = email
            self.repository = repository
            self.operations = operations
            self.onCreated = onCreated
            pendingCancelAfterLocalCreate = onCancelAfterLocalCreate
        }
    }
}

// MARK: - FormState Nested Types

extension CreateGPGKeyDialog.FormState {
    /// 表单与后台操作的阶段状态。
    enum Phase: Equatable {
        /// 编辑输入字段，可提交生成。
        case editing

        /// 正在预检服务器（服务器仓库）或在本机生成 GPG 密钥。
        case generating

        /// 正在从本机导出私钥并导入服务器及配置信任度。
        case importing

        /// 正在为已导入服务器的私钥补写 `ultimate` 信任度。
        case trusting

        /// 正在将新建密钥应用到目标签名配置。
        case applyingConfig

        /// 本机密钥已生成，但导入服务器失败；锁定表单并保留内存口令以便直接重试导入。
        case importFailed(key: SigningKey, reason: String)

        /// 本机密钥已生成且私钥已导入服务器，仅信任度配置失败；已清空内存口令并仅重试信任度配置。
        case trustFailed(key: SigningKey, reason: String, keyMissing: Bool = false)

        /// 密钥已创建（服务器仓库同时已导入并配置信任度），但应用目标配置失败或被拒绝。
        case configApplyFailed(
            key: SigningKey,
            isImportedToRemote: Bool,
            reason: ApplyFailureReason,
            canRetry: Bool
        )
    }

    /// 新建密钥后回写目标签名配置失败的细分原因。
    enum ApplyFailureReason: Equatable, Sendable {
        /// 创建期间全局签名配置已被手动切换或外部进程改写。
        case configurationChanged

        /// 读取或写入全局 Git 签名配置失败。
        case writeFailed

        /// 窗口已切换到其它仓库。
        case repositoryChanged

        /// 目标仓库当前不可写或写入队列拒绝了请求。
        case repositoryNotWritable

        /// 本地化失败原因文案。
        var localizedMessage: String {
            switch self {
            case .configurationChanged:
                AppLocalization.text("signing.createGPGKey.error.applyConfigurationChanged")

            case .writeFailed:
                AppLocalization.text("signing.createGPGKey.error.applyWriteFailed")

            case .repositoryChanged:
                AppLocalization.text("signing.createGPGKey.error.applyRepositoryChanged")

            case .repositoryNotWritable:
                AppLocalization.text("signing.createGPGKey.error.applyRepositoryNotWritable")
            }
        }
    }

    /// 新建密钥后应用到目标签名配置的显式处置结果。
    enum ApplyResult: Equatable, Sendable {
        /// 配置已成功应用。
        case applied

        /// 配置未能应用；标明原因与是否允许在当前对话框直接重试应用。
        case notApplied(reason: ApplyFailureReason, canRetry: Bool)
    }

    /// 前端即时表单校验失败原因，与 Rust `validate_gpg_key_input` 规则同源。
    enum ValidationError: Equatable {
        /// 姓名去除首尾空白后为空。
        case emptyName

        /// 姓名包含控制字符或 `<`、`>`。
        case invalidNameCharacters

        /// 邮箱去除首尾空白后为空。
        case emptyEmail

        /// 邮箱包含空白、控制字符、`<`、`>` 或缺少有效 `@` 分隔。
        case invalidEmailFormat

        /// 口令包含换行或控制字符。
        case invalidPassphraseCharacters

        /// 非空口令的首尾包含空白字符。
        case passphraseEdgeWhitespace

        /// 两次输入的口令 UTF-8 原始字节不一致。
        case passphraseMismatch

        /// 本地化错误文案。
        var localizedMessage: String {
            switch self {
            case .emptyName:
                AppLocalization.text("signing.createGPGKey.error.emptyName")

            case .invalidNameCharacters:
                AppLocalization.text("signing.createGPGKey.error.invalidName")

            case .emptyEmail:
                AppLocalization.text("signing.createGPGKey.error.emptyEmail")

            case .invalidEmailFormat:
                AppLocalization.text("signing.createGPGKey.error.invalidEmail")

            case .invalidPassphraseCharacters:
                AppLocalization.text("signing.createGPGKey.error.invalidPassphrase")

            case .passphraseEdgeWhitespace:
                AppLocalization.text("signing.createGPGKey.error.passphraseEdgeWhitespace")

            case .passphraseMismatch:
                AppLocalization.text("signing.createGPGKey.error.passphraseMismatch")
            }
        }
    }

    /// 新建与导入 GPG 密钥所需的异步操作集合；生产环境由宿主注入，测试可注入隔离替身。
    struct Operations: Sendable {
        /// 目标是否为服务器仓库。
        let isServer: Bool

        /// 阶段 1：服务器仓库预检远端 GPG 程序与版本；本机流程为 nil。
        let checkRemoteGPG: (@Sendable () async throws -> GnuPGVersion)?

        /// 阶段 2：在本机钥匙环中新建 GPG 签名密钥。
        let createLocalKey: @Sendable (CreateGPGKeyRequest) async throws -> SigningKey

        /// 阶段 3：从本机导出私钥并导入服务器及配置信任度；本机流程为 nil。
        let importToRemote: (@Sendable (_ fingerprint: String, _ passphrase: String) async throws -> Void)?

        /// 阶段 3 补偿：私钥已导入服务器时，仅核对远端私钥并补写 `ultimate` 信任度；本机流程为 nil。
        let trustRemoteKey: (@Sendable (_ fingerprint: String) async throws -> Void)?

        /// 构造仅本机生成的操作集合。
        static func local(
            createLocalKey: @escaping @Sendable (CreateGPGKeyRequest) async throws -> SigningKey
        ) -> Self {
            Self(
                isServer: false,
                checkRemoteGPG: nil,
                createLocalKey: createLocalKey,
                importToRemote: nil,
                trustRemoteKey: nil
            )
        }

        /// 构造服务器仓库操作集合（预检 → 本机生成 → 导入服务器 → 独立信任度重试）。
        static func server(
            checkRemoteGPG: @escaping @Sendable () async throws -> GnuPGVersion,
            createLocalKey: @escaping @Sendable (CreateGPGKeyRequest) async throws -> SigningKey,
            importToRemote: @escaping @Sendable (_ fingerprint: String, _ passphrase: String) async throws -> Void,
            trustRemoteKey: @escaping @Sendable (_ fingerprint: String) async throws -> Void
        ) -> Self {
            Self(
                isServer: true,
                checkRemoteGPG: checkRemoteGPG,
                createLocalKey: createLocalKey,
                importToRemote: importToRemote,
                trustRemoteKey: trustRemoteKey
            )
        }
    }
}
