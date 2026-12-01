import Foundation

// MARK: - RemoteCallbackRequest

/// Git 交互请求；令牌留在传输层，不传给 UI 或日志。
public struct RemoteCallbackRequest: Sendable {
    /// 回调类别。
    public enum Kind: String, Sendable, Codable {
        /// Git 的用户名或密码提示。
        case askpass

        /// 仓库所在机器的 SSH 私钥口令。
        case sshAskpass = "ssh-askpass"

        /// 必须交互编辑的文本。
        case editor

        /// 提交签名密钥的口令，来自 gpg 的 loopback 索取或 ssh-keygen 解锁签名私钥。
        case signing

        /// Git 凭据助手协议的请求：HTTPS 地址属于 ``GitCredentialScopes`` 时由账号令牌回答，不询问用户。
        case credential
    }

    /// 服务器主机别名或本机仓库路径，用于区分凭据上下文。
    public let host: String

    /// 本次回调的随机标识。
    public let id: String

    /// 来源操作标识。
    public let operation: String

    /// 提示类型，决定使用安全输入框还是文本编辑器。
    public let kind: Kind

    /// Git 或 SSH 的原始提示；凭据助手的请求是 Git 给的动作，`get` 或 `erase`。
    public let prompt: String

    /// 编辑器的初始文本，仅存在内存中；凭据助手的请求是 `<协议>://<主机>/<路径>` 形式的地址，不含用户名与密码。
    public let content: String?

    /// 发起回调的操作能否询问用户；不能时只用已存的凭据，取不到就按取消处理。
    public let isInteractive: Bool

    /// 创建从本机或远端中继读到的一次回调。
    package init(
        host: String,
        id: String,
        operation: String,
        kind: Kind,
        prompt: String,
        content: String?,
        isInteractive: Bool
    ) {
        self.id = id
        self.host = host
        self.operation = operation
        self.kind = kind
        self.prompt = prompt
        self.content = content
        self.isInteractive = isInteractive
    }
}
