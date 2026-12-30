import Foundation
import SpookyDomain

// MARK: - SigningKeys + macOS

extension SigningKeys {
    /// 查找 gpg 的目录：先是进程的 PATH，再是常见的安装位置；从访达启动的 App 只有系统自带的 PATH。
    public static var searchPaths: [String] {
        let path = ProcessInfo.processInfo.environment["PATH"] ?? ""
        let installs = ["/opt/homebrew/bin", "/usr/local/bin", "/usr/local/MacGPG2/bin"]
        return path.split(separator: ":").map(String.init) + installs
    }

    /// 去除首尾空白并展开开头的 `~` 或 `~/`；为空时返回 nil。
    ///
    /// - Parameters:
    ///   - path: 配置中的程序路径。
    ///   - home: 用户主目录。
    package static func expandedPath(_ path: String?, home: String = NSHomeDirectory()) -> String? {
        guard let trimmed = path?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmed.isEmpty else {
            return nil
        }

        if trimmed == "~" || trimmed.hasPrefix("~/") {
            return home + trimmed.dropFirst()
        }

        return trimmed
    }

    /// 本机的 OpenPGP 签名私钥在前，SSH agent 里的密钥在后；程序缺失或读取失败的一类为空。
    ///
    /// - Parameters:
    ///   - configuredProgram: 显式配置的本机 `gpg.program`；支持以 `~` 开头，未配置时为 nil。
    ///   - searchPaths: 依次查找 gpg 的目录。
    ///   - settings: 本机执行环境设置。
    public static func local(
        configuredProgram: String? = nil,
        searchPaths: [String] = searchPaths,
        settings: LocalExecutionSettings = LocalExecutionSettings()
    ) async -> [SigningKey] {
        await local(
            configuredProgram: expandedPath(configuredProgram),
            gpgSearchPaths: searchPaths,
            sshAddExecutable: "/usr/bin/ssh-add",
            settings: settings
        )
    }

    /// 探测本机可用的 GPG 程序与版本。
    ///
    /// - Parameters:
    ///   - configuredProgram: 显式配置的本机 `gpg.program`；支持以 `~` 开头，未配置时为 nil。
    ///   - searchPaths: 未显式配置时依次查找 `gpg` 与 `gpg2` 的目录。
    public static func resolveLocalGPG(
        configuredProgram: String? = nil,
        searchPaths: [String] = searchPaths
    ) async -> LocalGPGAvailability {
        await resolveLocalGPG(
            configuredProgram: expandedPath(configuredProgram),
            gpgSearchPaths: searchPaths
        )
    }

    /// 在本机 GPG 钥匙环中新建签名专用 GPG 密钥并返回其签名密钥记录。
    ///
    /// - Parameters:
    ///   - request: 姓名、邮箱、可选口令、算法与有效期。
    ///   - configuredProgram: 显式配置的本机 `gpg.program`；支持以 `~` 开头，未配置时为 nil。
    ///   - searchPaths: 未显式配置时依次查找 `gpg` 与 `gpg2` 的目录。
    public static func createLocalGPGKey(
        _ request: CreateGPGKeyRequest,
        configuredProgram: String? = nil,
        searchPaths: [String] = searchPaths
    ) async throws -> SigningKey {
        try await createLocalGPGKey(
            request,
            configuredProgram: expandedPath(configuredProgram),
            gpgSearchPaths: searchPaths
        )
    }

    /// 先预检远端 GPG，再从本机导出私钥并经加密 SSH 通道导入服务器及配置信任度。
    ///
    /// - Parameters:
    ///   - runner: 服务器仓库命令执行器。
    ///   - fingerprint: 本机已生成主密钥的完整指纹。
    ///   - passphrase: 解锁私钥的口令；无口令时为空字符串。
    ///   - configuredLocalProgram: 显式配置的本机 `gpg.program`；支持以 `~` 开头，未配置时为 nil。
    ///   - searchPaths: 未显式配置时依次查找本机 `gpg` 与 `gpg2` 的目录。
    public static func importLocalGPGKeyToRemote(
        runner: GitRunner,
        fingerprint: String,
        passphrase: String,
        configuredLocalProgram: String? = nil,
        searchPaths: [String] = searchPaths
    ) async throws {
        try await importLocalGPGKeyToRemote(
            runner: runner,
            fingerprint: fingerprint,
            passphrase: passphrase,
            configuredLocalProgram: expandedPath(configuredLocalProgram),
            gpgSearchPaths: searchPaths
        )
    }
}
