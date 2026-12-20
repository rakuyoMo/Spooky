import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - GnuPGVersion

/// GnuPG 的版本号，用来判断签名程序是否满足最低版本。
public struct GnuPGVersion: Sendable, Equatable, Comparable, CustomStringConvertible {
    /// 签名所需的最低 GnuPG 版本。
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

    /// 从 Rust FFI 版本号记录构造模型。
    package init(ffi version: FfiGnuPgVersion) {
        self.init(
            major: Int(version.major),
            minor: Int(version.minor),
            patch: Int(version.patch)
        )
    }

    /// 用已验证的数值创建版本。
    private init(major: Int, minor: Int, patch: Int) {
        self.major = major
        self.minor = minor
        self.patch = patch
    }

    /// 按数值比较版本，避免把 2.10 当作低于 2.9。
    public static func < (lhs: Self, rhs: Self) -> Bool {
        (lhs.major, lhs.minor, lhs.patch) < (rhs.major, rhs.minor, rhs.patch)
    }
}

// MARK: - SigningKeys + Service

extension SigningKeys {
    /// 并发列出本机的 OpenPGP 签名私钥（在前）与 SSH agent 密钥（在后）；程序缺失或读取失败的一类为空。
    ///
    /// - Parameters:
    ///   - gpgSearchPaths: 依次查找 gpg 的目录。
    ///   - sshAddExecutable: `ssh-add` 可执行文件路径。
    ///   - settings: 本机执行环境设置。
    public static func local(
        gpgSearchPaths: [String],
        sshAddExecutable: String,
        settings: LocalExecutionSettings = LocalExecutionSettings()
    ) async -> [SigningKey] {
        let overrides = settings.sshOverrides
            .sorted { $0.key < $1.key }
            .compactMap { key, value in
                value.map { FfiKeyValue(key: key, value: $0) }
            }

        guard
            let keys = try? await withRustCancellation({ token in
                await workingCopyListLocalSigningKeys(
                    gpgSearchPaths: gpgSearchPaths,
                    sshAddExecutable: sshAddExecutable,
                    sshEnvOverrides: overrides,
                    cancelToken: token
                )
            })
        else {
            return []
        }

        return keys.map(SigningKey.init(ffi:))
    }

    /// 本机程序作为 GnuPG 的版本：能执行，且 `--version` 输出的第一行是 GnuPG 的版本行。
    ///
    /// - Parameter program: 程序的绝对路径。
    /// - Returns: 程序的版本；不能执行或不是 GnuPG 时为 nil。
    public static func gnuPGVersion(_ program: String) async -> GnuPGVersion? {
        guard
            let version = try? await withRustCancellation({ token in
                await workingCopyGnuPgVersion(program: program, cancelToken: token)
            })
        else {
            return nil
        }

        return GnuPGVersion(ffi: version)
    }

    /// 由字面 SSH 公钥算出 `SHA256:` 指纹；不是字面公钥或公钥无法解码时为 nil。
    ///
    /// - Parameter configured: `key::` 开头或直接以密钥类型开头的公钥。
    public static func fingerprint(ofLiteral configured: String) -> String? {
        workingCopySshLiteralFingerprint(configured: configured)
    }
}
