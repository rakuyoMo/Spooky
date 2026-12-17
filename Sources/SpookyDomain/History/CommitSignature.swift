import Foundation
import SpookyCoreBindings

// MARK: - SignatureStatus

/// 签名的校验结果，原始值是 Git `%G?` 的字母。
public enum SignatureStatus: String, Sendable, CaseIterable {
    /// 签名有效且密钥受信任。
    case good = "G"

    /// 签名与内容对不上。
    case bad = "B"

    /// 签名有效，但密钥的可信度未知，或 SSH 密钥不在 allowed signers 里。
    case unknownValidity = "U"

    /// 签名有效但已过期。
    case expiredSignature = "X"

    /// 签名有效但签名密钥已过期。
    case expiredKey = "Y"

    /// 签名有效但签名密钥已吊销。
    case revokedKey = "R"

    /// 带签名但无法校验，如缺少公钥、没有配置 allowed signers 或找不到签名程序。
    case cannotCheck = "E"

    /// 没有签名。
    case unsigned = "N"

    /// 从 Rust FFI 签名状态构造领域枚举。
    package init(ffi: FfiSignatureStatus) {
        switch ffi {
        case .good:
            self = .good

        case .bad:
            self = .bad

        case .unknownValidity:
            self = .unknownValidity

        case .expired:
            self = .expiredSignature

        case .expiredKey:
            self = .expiredKey

        case .revokedKey:
            self = .revokedKey

        case .cannotCheck:
            self = .cannotCheck

        case .unsigned:
            self = .unsigned
        }
    }
}

// MARK: - CommitSignature

/// 提交或附注标签的签名：状态、签名者与密钥。
public struct CommitSignature: Sendable, Equatable {
    /// 与 ``parse(_:)`` 配套的 log 格式：哈希、状态、签名者、签名密钥、主密钥指纹与签名密钥指纹，以 NUL 分隔。
    package static let format = "--format=tformat:%H%x00%G?%x00%GS%x00%GK%x00%GP%x00%GF"

    /// 校验结果。
    public let status: SignatureStatus

    /// 签名者：OpenPGP 为密钥的用户 ID，SSH 为 allowed signers 里匹配到的身份；取不到时为空。
    public let signer: String

    /// 签名所用的密钥：OpenPGP 为密钥 ID，SSH 为密钥指纹。
    public let key: String

    /// OpenPGP 主密钥的指纹；SSH 签名为空。
    public let primaryFingerprint: String

    /// 签名所用密钥的指纹：OpenPGP 为签名子密钥的指纹，SSH 为 `SHA256:` 开头的指纹；取不到时为空。
    public let fingerprint: String

    /// 是否 SSH 签名：Git 给出的指纹以 `SHA256:` 开头。
    public var isSSH: Bool { fingerprint.hasPrefix("SHA256:") }

    /// 界面显示的短标识：OpenPGP 取主密钥指纹、SSH 取 SHA-256 指纹的末 8 个字符；缺值时为 nil，不拿密钥 ID 代替。
    public var shortKeyID: String? {
        let source = isSSH ? fingerprint : primaryFingerprint

        return source.isEmpty ? nil : String(source.suffix(8))
    }

    /// 签名者为 “姓名 <邮箱>” 时拆出的姓名；SSH 签名者只有一个身份，没有姓名。
    public var name: String? { identity?.name }

    /// 签名者为 “姓名 <邮箱>” 时拆出的邮箱。
    public var email: String? { identity?.email }

    /// 按最后一组尖括号拆开签名者。
    private var identity: (name: String, email: String)? {
        guard
            signer.hasSuffix(">"),
            let open = signer.range(of: " <", options: .backwards)
        else { return nil }

        let name = signer[..<open.lowerBound].trimmingCharacters(in: .whitespaces)
        let email = signer[open.upperBound...].dropLast()

        guard !name.isEmpty, !email.isEmpty else {
            return nil
        }

        return (name, String(email))
    }

    /// 创建一份签名记录。
    public init(
        status: SignatureStatus,
        signer: String = "",
        key: String = "",
        primaryFingerprint: String = "",
        fingerprint: String = ""
    ) {
        self.status = status
        self.signer = signer
        self.key = key
        self.primaryFingerprint = primaryFingerprint
        self.fingerprint = fingerprint
    }

    /// 从 Rust FFI 签名记录构造领域模型。
    package init(ffi: FfiCommitSignature) {
        self.init(
            status: SignatureStatus(ffi: ffi.status),
            signer: ffi.signer,
            key: ffi.key,
            primaryFingerprint: ffi.primaryFingerprint,
            fingerprint: ffi.fingerprint
        )
    }

    /// 经 Rust 核心解析 ``format`` 的输出，每个提交六个 NUL 字段。
    package static func parse(_ data: Data) throws -> [String: Self] {
        let entries: [FfiSignatureEntry]

        do {
            entries = try historyParseCommitSignatures(data: data)
        } catch {
            throw RepositoryReadError.fromFfiHistoryError(error)
        }

        return Dictionary(
            uniqueKeysWithValues: entries.map {
                // swiftformat:disable:next acronyms
                ($0.commitId, Self(ffi: $0.signature))
            }
        )
    }
}
