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
            var identifier = configured.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()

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

// MARK: - GnuPGVersion

/// GnuPG 的版本号，用来判断签名程序是否满足最低版本。
public struct GnuPGVersion: Sendable, Equatable, Hashable, Comparable, CustomStringConvertible {
    /// 签名与新建密钥所需的最低 GnuPG 版本。
    public static let minimum = Self(major: 2, minor: 1, patch: 0)

    /// 主版本号。
    public let major: Int

    /// 次版本号。
    public let minor: Int

    /// 修订号；版本行里没有时为 0。
    public let patch: Int

    /// 写成 “主.次.修订”。
    public var description: String {
        "\(major).\(minor).\(patch)"
    }

    /// 用已验证的数值创建版本。
    public init(major: Int, minor: Int, patch: Int) {
        self.major = major
        self.minor = minor
        self.patch = patch
    }

    /// 从 Rust FFI 版本号记录构造模型。
    package init(ffi version: FfiGnuPgVersion) {
        self.init(
            major: Int(version.major),
            minor: Int(version.minor),
            patch: Int(version.patch)
        )
    }

    /// 按数值比较版本，避免把 2.10 当作低于 2.9。
    public static func < (lhs: Self, rhs: Self) -> Bool {
        (lhs.major, lhs.minor, lhs.patch) < (rhs.major, rhs.minor, rhs.patch)
    }
}

// MARK: - GPGKeyAlgorithm

/// 新建 GPG 签名密钥可选的密钥算法。
public enum GPGKeyAlgorithm: String, Sendable, CaseIterable, Hashable {
    /// RSA 4096 位签名专用主密钥（默认）。
    case rsa4096

    /// Ed25519 签名专用主密钥。
    case ed25519

    /// 转换为 Rust FFI 算法枚举。
    package var ffiValue: FfiGpgKeyAlgorithm {
        switch self {
        case .rsa4096: .rsa4096
        case .ed25519: .ed25519
        }
    }
}

// MARK: - GPGKeyExpiration

/// 新建 GPG 签名密钥可选的有效期。
public enum GPGKeyExpiration: String, Sendable, CaseIterable, Hashable {
    /// 永不过期（`0`，默认）。
    case never

    /// 1 年（`1y`）。
    case oneYear

    /// 2 年（`2y`）。
    case twoYears

    /// 转换为 Rust FFI 有效期枚举。
    package var ffiValue: FfiGpgKeyExpiration {
        switch self {
        case .never: .never
        case .oneYear: .oneYear
        case .twoYears: .twoYears
        }
    }
}

// MARK: - CreateGPGKeyRequest

/// 在本机 GPG 钥匙环中新建签名专用主密钥的完整请求参数。
public struct CreateGPGKeyRequest: Sendable, Equatable {
    /// 提交人姓名。
    public let name: String

    /// 提交人邮箱。
    public let email: String

    /// 可选口令；空字符串表示生成无口令密钥。
    public let passphrase: String

    /// 密钥算法。
    public let algorithm: GPGKeyAlgorithm

    /// 密钥有效期。
    public let expiration: GPGKeyExpiration

    /// 构造新建 GPG 签名密钥请求。
    public init(
        name: String,
        email: String,
        passphrase: String = "",
        algorithm: GPGKeyAlgorithm = .rsa4096,
        expiration: GPGKeyExpiration = .never
    ) {
        self.name = name
        self.email = email
        self.passphrase = passphrase
        self.algorithm = algorithm
        self.expiration = expiration
    }
}

// MARK: - LocalGPGAvailability

/// 本机 GPG 可用性探测结果。
public enum LocalGPGAvailability: Sendable, Equatable, Hashable {
    /// 找到满足最低版本要求（`>= 2.1.0`）的可执行 GnuPG 程序。
    case available(program: String, version: GnuPGVersion)

    /// 未在搜索目录中找到可用的 GnuPG 程序。
    case notFound

    /// 显式配置的 `gpg.program` 不可执行或不是有效的 GnuPG 程序。
    case invalidConfiguredProgram(program: String)

    /// 仅找到低于最低版本要求（`2.1.0`）的 GnuPG 程序。
    case outdated(program: String, version: GnuPGVersion)

    /// 当前本机是否存在满足最低版本要求的可用 GPG 程序。
    public var isAvailable: Bool {
        if case .available = self {
            return true
        }

        return false
    }

    /// 从 Rust FFI 探测结果构造领域模型。
    package init(ffi availability: FfiLocalGpgAvailability) {
        switch availability {
        case .available(let program, let version):
            self = .available(program: program, version: GnuPGVersion(ffi: version))

        case .notFound:
            self = .notFound

        case .invalidConfiguredProgram(let program):
            self = .invalidConfiguredProgram(program: program)

        case .outdated(let program, let version):
            self = .outdated(program: program, version: GnuPGVersion(ffi: version))
        }
    }
}

// MARK: - GPGInputErrorKind

/// GPG 密钥输入校验失败的细分原因。
public enum GPGInputErrorKind: Sendable, Equatable, Hashable {
    /// 姓名去除首尾空白后为空。
    case emptyName

    /// 姓名包含控制字符或 `<`、`>` 尖括号。
    case invalidNameCharacters

    /// 邮箱去除首尾空白后为空。
    case emptyEmail

    /// 邮箱格式无效或包含空白、控制字符、尖括号。
    case invalidEmailFormat

    /// 口令包含换行、控制字符或非法编码。
    case invalidPassphraseCharacters

    /// 非空口令的首尾包含空白字符。
    case passphraseEdgeWhitespace

    /// 指纹格式无效。
    case invalidFingerprint

    /// 从 Rust FFI 输入校验原因枚举构造领域模型。
    package init(ffi kind: FfiGpgInputErrorKind) {
        switch kind {
        case .emptyName: self = .emptyName
        case .invalidNameCharacters: self = .invalidNameCharacters
        case .emptyEmail: self = .emptyEmail
        case .invalidEmailFormat: self = .invalidEmailFormat
        case .invalidPassphraseCharacters: self = .invalidPassphraseCharacters
        case .passphraseEdgeWhitespace: self = .passphraseEdgeWhitespace
        case .invalidFingerprint: self = .invalidFingerprint
        }
    }
}

// MARK: - GPGKeyCreationError

/// 新建、导出或向服务器导入 GPG 签名密钥过程中的结构化领域错误（不携带外部原始标准错误文本）。
public enum GPGKeyCreationError: Error, Sendable, Equatable, Hashable {
    /// 表单字段或指纹未通过合法性校验。
    case invalidInput(GPGInputErrorKind)

    /// 本机未找到可用的 `gpg` 程序。
    case localGPGNotFound

    /// 显式配置的本机 `gpg.program` 不可执行或不是有效 GnuPG。
    case invalidConfiguredLocalGPG(program: String)

    /// 本机 `gpg` 版本低于最低要求 `2.1.0`。
    case localGPGOutdated(program: String, version: GnuPGVersion)

    /// 本机生成 GPG 密钥失败或未能解析指纹。
    case generationFailed(exitCode: Int32? = nil)

    /// 本机导出 GPG 私钥失败或输出为空。
    case exportFailed(exitCode: Int32? = nil)

    /// 服务器 SSH 连接不可用或目标不是远端仓库。
    case remoteUnavailable

    /// 服务器未安装 `gpg` 或仓库配置的 `gpg.program` 不可执行。
    case remoteGPGUnavailable(exitCode: Int32? = nil)

    /// 服务器 `gpg` 版本低于最低要求 `2.1.0`。
    case remoteGPGOutdated(version: GnuPGVersion)

    /// 向服务器导入私钥或核对远端签名私钥失败。
    case remoteImportFailed(exitCode: Int32? = nil)

    /// 远端私钥已确认导入，但写入 `ultimate` 信任度失败。
    case remoteTrustFailed(exitCode: Int32? = nil)

    /// 操作被协作取消。
    case cancelled

    /// 从 Rust FFI GPG 密钥错误构造领域错误。
    package init(ffi error: FfiGpgKeyError) {
        switch error {
        case .InvalidInput(let reason):
            self = .invalidInput(GPGInputErrorKind(ffi: reason))

        case .LocalGpgNotFound:
            self = .localGPGNotFound

        case .InvalidConfiguredLocalGpg(let program):
            self = .invalidConfiguredLocalGPG(program: program)

        case .LocalGpgOutdated(let program, let version):
            self = .localGPGOutdated(program: program, version: GnuPGVersion(ffi: version))

        case .GenerationFailed(let exitCode):
            self = .generationFailed(exitCode: exitCode)

        case .ExportFailed(let exitCode):
            self = .exportFailed(exitCode: exitCode)

        case .RemoteUnavailable:
            self = .remoteUnavailable

        case .RemoteGpgUnavailable(let exitCode):
            self = .remoteGPGUnavailable(exitCode: exitCode)

        case .RemoteGpgOutdated(let version):
            self = .remoteGPGOutdated(version: GnuPGVersion(ffi: version))

        case .RemoteImportFailed(let exitCode):
            self = .remoteImportFailed(exitCode: exitCode)

        case .RemoteTrustFailed(let exitCode):
            self = .remoteTrustFailed(exitCode: exitCode)

        case .Cancelled:
            self = .cancelled
        }
    }
}
