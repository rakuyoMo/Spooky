import Foundation
import SpookyCoreBindings

// MARK: - GlobalGitConfiguration

/// 本机全局 Git 配置里设置窗口读写的几项：提交人身份与提交签名。
public struct GlobalGitConfiguration: Sendable, Equatable {
    /// 配置键，都是 Git 规范化后的小写写法。
    public enum Key {
        /// 提交人姓名。
        public static let userName = "user.name"

        /// 提交人邮箱。
        public static let userEmail = "user.email"

        /// 签名密钥。
        public static let signingKey = "user.signingkey"

        /// 签名格式。
        public static let signingFormat = "gpg.format"

        /// 每次提交都签名。
        public static let signsCommits = "commit.gpgsign"

        /// OpenPGP 签名程序。
        public static let gpgProgram = "gpg.program"

        /// 显式 OpenPGP 签名程序（与 `gpg.program` 同义，按出现顺序覆盖）。
        public static let gpgOpenpgpProgram = "gpg.openpgp.program"

        /// SSH 签名程序。
        public static let sshProgram = "gpg.ssh.program"

        /// 校验 SSH 签名用的 allowed signers 文件。
        public static let allowedSignersFile = "gpg.ssh.allowedsignersfile"
    }

    /// 读取的键；`--get-regexp` 匹配的是 Git 规范化后的小写键名。
    package static let pattern = "^(user\\.(name|email|signingkey)|commit\\.gpgsign|gpg\\.(format|program)"
        + "|gpg\\.openpgp\\.program|gpg\\.ssh\\.(program|allowedsignersfile))$"

    /// `user.name`；未配置时为 nil。
    public var userName: String?

    /// `user.email`；未配置时为 nil。
    public var userEmail: String?

    /// `user.signingkey`；未配置时为 nil。
    public var signingKey: String?

    /// `gpg.format`；未配置时为 nil，Git 按 OpenPGP 处理。
    public var signingFormat: SigningFormat?

    /// `commit.gpgsign`。
    public var signsCommits: Bool

    /// `gpg.program`；未配置时 Git 在 PATH 里找 gpg。
    public var gpgProgram: String?

    /// `gpg.openpgp.program`；未配置时为 nil。
    public var gpgOpenpgpProgram: String?

    /// 生效的 OpenPGP 签名程序：按配置出现顺序应用 `gpg.program` 与 `gpg.openpgp.program` 末项覆盖（空值或纯空白清除生效值）。
    public var effectiveGPGProgram: String?

    /// `gpg.ssh.program`；未配置时 Git 使用 ssh-keygen。
    public var sshProgram: String?

    /// `gpg.ssh.allowedSignersFile`。
    public var allowedSignersFile: String?

    /// 创建配置快照；不传的项都是未配置。
    public init(
        userName: String? = nil,
        userEmail: String? = nil,
        signingKey: String? = nil,
        signingFormat: SigningFormat? = nil,
        signsCommits: Bool = false,
        gpgProgram: String? = nil,
        gpgOpenpgpProgram: String? = nil,
        effectiveGPGProgram: String? = nil,
        sshProgram: String? = nil,
        allowedSignersFile: String? = nil
    ) {
        self.userName = userName
        self.userEmail = userEmail
        self.signingKey = signingKey
        self.signingFormat = signingFormat
        self.signsCommits = signsCommits
        self.gpgProgram = gpgProgram
        self.gpgOpenpgpProgram = gpgOpenpgpProgram
        self.effectiveGPGProgram = effectiveGPGProgram
        self.sshProgram = sshProgram
        self.allowedSignersFile = allowedSignersFile
    }

    /// 从 Rust FFI 全局配置快照构造领域层快照。
    package init(ffiConfig: FfiGlobalGitConfiguration) {
        self.init(
            userName: ffiConfig.userName,
            userEmail: ffiConfig.userEmail,
            signingKey: ffiConfig.signingKey,
            signingFormat: ffiConfig.signingFormat.map(SigningFormat.init(ffiFormat:)),
            signsCommits: ffiConfig.signsCommits,
            gpgProgram: ffiConfig.gpgProgram,
            gpgOpenpgpProgram: ffiConfig.gpgOpenpgpProgram,
            effectiveGPGProgram: ffiConfig.effectiveGpgProgram,
            sshProgram: ffiConfig.sshProgram,
            allowedSignersFile: ffiConfig.allowedSignersFile
        )
    }

    /// 解析 `config -z --get-regexp` 的输出；同一键出现多次时与 Git 一样以最后一个为准。
    package static func parse(_ data: Data) throws -> Self {
        do {
            return Self(ffiConfig: try configParseGlobalConfiguration(data: data))
        } catch FfiConfigurationError.MalformedOutput(let context) {
            throw RepositoryReadError.malformedOutput(context)
        }
    }
}

// MARK: - SigningFormat + FFI

extension SigningFormat {
    /// 从 Rust FFI 签名格式枚举转换。
    package init(ffiFormat: FfiSigningFormat) {
        switch ffiFormat {
        case .openPgp:
            self = .openpgp

        case .x509:
            self = .x509

        case .ssh:
            self = .ssh
        }
    }
}
