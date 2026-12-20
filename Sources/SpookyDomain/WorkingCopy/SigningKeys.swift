import Foundation
import SpookyCoreBindings

// MARK: - SigningKey

/// 本机一把可以为提交签名的密钥：gpg 钥匙环里的私钥，或 SSH agent 里的密钥。
public struct SigningKey: Sendable, Hashable {
    /// 签名格式，只会是 OpenPGP 或 SSH。
    public let format: SigningFormat

    /// 写入 `user.signingkey` 的值：OpenPGP 为主密钥的完整指纹，SSH 为 `key::` 加 `ssh-add -L` 列出的那一行，即类型、公钥与注释。
    public let value: String

    /// 指纹：OpenPGP 为大写十六进制的主密钥指纹，SSH 为 `SHA256:` 开头的公钥指纹。
    public let fingerprint: String

    /// OpenPGP 密钥的主用户标识，如 “姓名 <邮箱>”；SSH 密钥没有。
    public let signer: String?

    /// SSH 公钥的注释，ssh-add 加入的密钥通常是私钥路径；OpenPGP 密钥没有。
    public let comment: String?

    /// SSH 密钥在 `ssh-add -L` 里的那一行：类型、Base64 公钥与注释，即写入的值去掉 `key::`；OpenPGP 密钥为 nil。
    public var publicKeyLine: String? {
        format == .ssh ? String(value.dropFirst(SigningKeys.literalPrefix.count)) : nil
    }

    /// 创建一把签名密钥。
    public init(format: SigningFormat, value: String, fingerprint: String, signer: String?, comment: String?) {
        self.format = format
        self.value = value
        self.fingerprint = fingerprint
        self.signer = signer
        self.comment = comment
    }

    /// 从 FFI 签名密钥记录构造领域模型。
    package init(ffi key: FfiSigningKey) {
        self.init(
            format: SigningFormat(ffiFormat: key.format),
            value: key.value,
            fingerprint: key.fingerprint,
            signer: key.signer,
            comment: key.comment
        )
    }

    /// 判断 `user.signingkey` 的值是否指向这把密钥。
    ///
    /// OpenPGP 认完整指纹与长短密钥 ID，允许 `0x` 前缀与表示 “就用这把子密钥” 的 `!` 后缀；
    /// SSH 认类型与公钥都相同的字面值，注释不同也算同一把。路径等其它写法无法在本机判断，一律不匹配。
    ///
    /// - Parameter configured: 配置里的签名密钥。
    public func matches(_ configured: String) -> Bool {
        switch format {
        case .ssh:
            guard
                let configuredFingerprint = workingCopySshLiteralFingerprint(configured: configured),
                let ownFingerprint = workingCopySshLiteralFingerprint(configured: value)
            else {
                return false
            }

            return configuredFingerprint == ownFingerprint

        case .openpgp, .x509:
            var identifier = configured.trimmingCharacters(in: .whitespaces).uppercased()

            if identifier.hasPrefix("0X") {
                identifier.removeFirst(2)
            }

            if identifier.hasSuffix("!") {
                identifier.removeLast()
            }

            // 短 ID 是 8 位，再短就会误配其它密钥。
            guard identifier.count >= 8, identifier.allSatisfy(\.isHexDigit) else {
                return false
            }

            return fingerprint.hasSuffix(identifier)
        }
    }
}

// MARK: - SigningKeys

/// 签名密钥的常量定义；指纹计算与进程执行分别位于跨平台服务层与平台适配层。
public enum SigningKeys {
    /// `user.signingkey` 中字面 SSH 公钥的前缀。
    package static let literalPrefix = "key::"
}
