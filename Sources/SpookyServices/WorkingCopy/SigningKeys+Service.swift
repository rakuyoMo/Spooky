import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - SigningKeys + Service

extension SigningKeys {
    /// 并发列出本机的 OpenPGP 签名私钥（在前）与 SSH agent 密钥（在后）；程序缺失或读取失败的一类为空。
    ///
    /// - Parameters:
    ///   - configuredProgram: 显式配置的本机 `gpg.program` 路径；未配置时为 nil。
    ///   - gpgSearchPaths: 依次查找 gpg 的目录。
    ///   - sshAddExecutable: `ssh-add` 可执行文件路径。
    ///   - settings: 本机执行环境设置。
    public static func local(
        configuredProgram: String? = nil,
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
                    configuredGpgProgram: configuredProgram,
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

    /// 统一探测本机可用的 GPG 程序与版本：显式配置时仅校验该程序，否则按搜索目录依次查找 `gpg` 与 `gpg2`。
    ///
    /// - Parameters:
    ///   - configuredProgram: 显式配置的本机 `gpg.program`；未配置时为 nil。
    ///   - gpgSearchPaths: 依次查找 `gpg` 与 `gpg2` 的目录。
    public static func resolveLocalGPG(
        configuredProgram: String?,
        gpgSearchPaths: [String]
    ) async -> LocalGPGAvailability {
        guard
            let availability = try? await withRustCancellation({ token in
                await workingCopyResolveLocalGpg(
                    configuredProgram: configuredProgram,
                    searchPaths: gpgSearchPaths,
                    cancelToken: token
                )
            })
        else {
            return .notFound
        }

        return LocalGPGAvailability(ffi: availability)
    }

    /// 读取当前仓库生效的 `gpg.openpgp.program` 或 `gpg.program` 路径；未配置时返回 nil。
    ///
    /// - Parameter runner: 仓库命令执行器。
    public static func effectiveGPGProgram(runner: GitRunner) async throws -> String? {
        try await runner.remote?.requireBundledWrapper()

        do {
            return try await withRustCancellation { token in
                try await workingCopyEffectiveGpgProgram(
                    runner: runner.ffi,
                    cancelToken: token
                )
            }
        } catch {
            throw RustErrorMapping.mapWorkingCopyServiceError(error)
        }
    }

    /// 在本机 GPG 钥匙环中以纯内存批处理方式新建签名专用 GPG 密钥并返回其签名密钥记录。
    ///
    /// - Parameters:
    ///   - request: 姓名、邮箱、可选口令、算法与有效期。
    ///   - configuredProgram: 显式配置的本机 `gpg.program`；未配置时为 nil。
    ///   - gpgSearchPaths: 未显式配置时依次查找 `gpg` 与 `gpg2` 的目录。
    public static func createLocalGPGKey(
        _ request: CreateGPGKeyRequest,
        configuredProgram: String?,
        gpgSearchPaths: [String]
    ) async throws -> SigningKey {
        do {
            let ffiKey = try await withRustCancellation { token in
                try await workingCopyCreateLocalGpgKey(
                    name: request.name,
                    email: request.email,
                    passphrase: request.passphrase,
                    algorithm: request.algorithm.ffiValue,
                    expiration: request.expiration.ffiValue,
                    configuredProgram: configuredProgram,
                    searchPaths: gpgSearchPaths,
                    cancelToken: token
                )
            }

            return SigningKey(ffi: ffiKey)
        } catch {
            throw mapGPGKeyError(error)
        }
    }

    /// 预检远端服务器仓库生效的 GPG 程序是否可用且满足最低版本要求（`2.1.0`）。
    ///
    /// - Parameter runner: 服务器仓库命令执行器。
    public static func checkRemoteGPG(runner: GitRunner) async throws -> GnuPGVersion {
        try await runner.remote?.requireBundledWrapper()

        do {
            let version = try await withRustCancellation { token in
                try await workingCopyCheckRemoteGpg(
                    runner: runner.ffi,
                    cancelToken: token
                )
            }

            return GnuPGVersion(ffi: version)
        } catch {
            throw mapGPGKeyError(error)
        }
    }

    /// 先预检远端 GPG，再从本机导出指定指纹的私钥并经加密 SSH 通道导入服务器及写入 `ultimate` 信任度。
    ///
    /// - Parameters:
    ///   - runner: 服务器仓库命令执行器。
    ///   - fingerprint: 本机已生成 GPG 主密钥的完整指纹。
    ///   - passphrase: 解锁本机私钥导出与远端导入的口令；无口令时为空字符串。
    ///   - configuredLocalProgram: 显式配置的本机 `gpg.program`；未配置时为 nil。
    ///   - gpgSearchPaths: 未显式配置时依次查找本机 `gpg` 与 `gpg2` 的目录。
    public static func importLocalGPGKeyToRemote(
        runner: GitRunner,
        fingerprint: String,
        passphrase: String,
        configuredLocalProgram: String?,
        gpgSearchPaths: [String]
    ) async throws {
        try await runner.remote?.requireBundledWrapper()

        do {
            try await withRustCancellation { token in
                try await workingCopyImportLocalGpgKeyToRemote(
                    runner: runner.ffi,
                    fingerprint: fingerprint,
                    passphrase: passphrase,
                    configuredLocalProgram: configuredLocalProgram,
                    localSearchPaths: gpgSearchPaths,
                    cancelToken: token
                )
            }
        } catch {
            throw mapGPGKeyError(error)
        }
    }

    /// 仅对已导入远端服务器的指定指纹核对签名私钥并幂等写入 `ultimate` 信任度，不重新导出或重传私钥。
    ///
    /// - Parameters:
    ///   - runner: 服务器仓库命令执行器。
    ///   - fingerprint: 已导入服务器的 GPG 主密钥完整指纹。
    public static func trustRemoteGPGKey(
        runner: GitRunner,
        fingerprint: String
    ) async throws {
        try await runner.remote?.requireBundledWrapper()

        do {
            try await withRustCancellation { token in
                try await workingCopyTrustRemoteGpgKey(
                    runner: runner.ffi,
                    fingerprint: fingerprint,
                    cancelToken: token
                )
            }
        } catch {
            throw mapGPGKeyError(error)
        }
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

    /// 将 FFI GPG 密钥错误或取消错误统一映射为领域错误类型。
    private static func mapGPGKeyError(_ error: any Error) -> any Error {
        if let ffiError = error as? FfiGpgKeyError {
            return GPGKeyCreationError(ffi: ffiError)
        }

        if error is CancellationError {
            return GPGKeyCreationError.cancelled
        }

        return error
    }
}
