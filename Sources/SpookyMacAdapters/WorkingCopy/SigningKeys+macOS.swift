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
        await local(
            gpgSearchPaths: searchPaths,
            sshAddExecutable: "/usr/bin/ssh-add",
            settings: settings
        )
    }
}
