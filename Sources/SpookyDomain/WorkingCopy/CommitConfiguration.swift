import Foundation
import SpookyCoreBindings

// MARK: - SigningFormat

/// 提交签名的格式，对应 Git 的 `gpg.format`。
public enum SigningFormat: String, Sendable, CaseIterable {
    /// gpg 签名，Git 的默认格式。
    case openpgp

    /// gpgsm 的 X.509 证书签名。
    case x509

    /// ssh-keygen 签名。
    case ssh

    /// 按密钥写法推断格式：SSH 公钥路径或字面公钥使用 SSH，其余视为 OpenPGP 密钥标识。
    ///
    /// - Parameter key: `user.signingkey` 的值。
    public init(key: String) {
        let literal = ["key::", "ssh-", "sk-ssh-", "ecdsa-sha2-", "sk-ecdsa-sha2-"]
            .contains { key.hasPrefix($0) }

        self = literal || key.contains("/") || key.hasPrefix("~") || key.hasSuffix(".pub") ? .ssh : .openpgp
    }
}

// MARK: - CommitConfiguration

/// 提交区需要的生效配置：身份、签名、注释字符与提交钩子，都取自仓库所在机器。
public struct CommitConfiguration: Sendable, Equatable {
    /// 生效的 `user.name`；未配置时为 nil。
    public let userName: String?

    /// 生效的 `user.email`；未配置时为 nil。
    public let userEmail: String?

    /// 生效的 `user.signingkey`；为 nil 时 OpenPGP 按提交人身份选择密钥。
    public let signingKey: String?

    /// 生效的签名格式。
    public let signingFormat: SigningFormat

    /// `commit.gpgsign` 打开时每次提交都签名。
    public let signsCommits: Bool

    /// 注释行的前缀；`auto` 时 Git 会选用信息里没有出现过的字符，因此用户输入不含注释行，记为 nil。
    public let commentPrefix: String?

    /// 仓库启用了 pre-commit 或 commit-msg 钩子时才提供跳过钩子的选项。
    public let hasCommitHooks: Bool

    /// 创建配置快照。
    public init(
        userName: String? = nil,
        userEmail: String? = nil,
        signingKey: String? = nil,
        signingFormat: SigningFormat = .openpgp,
        signsCommits: Bool = false,
        commentPrefix: String? = "#",
        hasCommitHooks: Bool = false
    ) {
        self.userName = userName
        self.userEmail = userEmail
        self.signingKey = signingKey
        self.signingFormat = signingFormat
        self.signsCommits = signsCommits
        self.commentPrefix = commentPrefix
        self.hasCommitHooks = hasCommitHooks
    }

    /// 从 FFI 提交配置记录构造领域模型。
    package init(ffi config: FfiCommitConfiguration) {
        self.init(
            userName: config.userName,
            userEmail: config.userEmail,
            signingKey: config.signingKey,
            signingFormat: SigningFormat(ffiFormat: config.signingFormat),
            signsCommits: config.signsCommits,
            commentPrefix: config.commentPrefix,
            hasCommitHooks: config.hasCommitHooks
        )
    }
}
