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

    /// 本机的 OpenPGP 签名私钥在前，SSH agent 里的密钥在后；程序缺失或读取失败的一类为空。
    ///
    /// - Parameters:
    ///   - searchPaths: 依次查找 gpg 的目录。
    ///   - settings: 本机执行环境设置。
    public static func local(
        searchPaths: [String] = searchPaths,
        settings: LocalExecutionSettings = LocalExecutionSettings()
    ) async -> [SigningKey] {
        async let openPGP = secretKeys(searchPaths: searchPaths)
        async let ssh = agentKeys(settings: settings)

        return await openPGP + ssh
    }

    /// 由字面 SSH 公钥算出 `SHA256:` 指纹；不是字面公钥或公钥无法解码时为 nil。
    ///
    /// - Parameter configured: `key::` 开头或直接以密钥类型开头的公钥。
    public static func fingerprint(ofLiteral configured: String) -> String? {
        fingerprint(ofLiteral: configured, using: AppleCryptoAndRandom())
    }

    /// 使用当前平台摘要端口解析 `ssh-add -L` 输出。
    static func parseAgentKeys(_ data: Data) -> [SigningKey] {
        parseAgentKeys(data, using: AppleCryptoAndRandom())
    }
}

// MARK: - Private

extension SigningKeys {
    /// 在查找目录里找到可执行的 gpg，列出本机的签名私钥。
    private static func secretKeys(searchPaths: [String]) async -> [SigningKey] {
        let program = searchPaths
            .map { URL(fileURLWithPath: $0).appending(path: "gpg").path }
            .first { FileManager.default.isExecutableFile(atPath: $0) }

        guard let program else { return [] }

        // 批处理模式不会弹出 pinentry，也不会顺带更新信任数据库。
        let arguments = [
            "--batch", "--no-tty", "--no-auto-check-trustdb",
            "--with-colons", "--with-fingerprint", "--list-secret-keys",
        ]

        let result = try? await CommandExecutor.execute(
            executable: program,
            processArguments: arguments,
            arguments: ["gpg"] + arguments
        )

        return result.map { parseSecretKeys($0.standardOutput) } ?? []
    }

    /// 列出所选 SSH agent 里的公钥；agent 没有密钥时 ssh-add 以 1 退出，连不上 agent 时以 2 退出，都视为没有。
    private static func agentKeys(settings: LocalExecutionSettings) async -> [SigningKey] {
        let result = try? await CommandExecutor.execute(
            executable: "/usr/bin/ssh-add",
            processArguments: ["-L"],
            arguments: ["ssh-add", "-L"],
            environment: .inherit.updating(settings.sshOverrides),
            acceptedExitCodes: [0, 1]
        )

        return result.map { parseAgentKeys($0.standardOutput, using: AppleCryptoAndRandom()) } ?? []
    }
}
