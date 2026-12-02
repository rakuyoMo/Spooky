import Foundation
import SpookyDomain

// MARK: - SignatureVerification

/// 校验签名时使用的 gpg：经包装器的 gpg 入口关闭自动取钥与信任库检查，校验不会卡在网络上。
///
/// 服务器仓库的每条命令都已把 gpg 程序配置为包装器；本机仓库为这次校验临时安装同一个包装器。
enum SignatureVerification {
    /// 准备好 gpg 程序后执行校验命令。
    ///
    /// - Parameter body: 接收要加在命令前面的全局参数；服务器仓库为空。
    static func run<T>(on runner: GitRunner, _ body: ([String]) async throws -> T) async throws -> T {
        guard runner.remote == nil else {
            return try await body([])
        }

        let directory = URL(fileURLWithPath: "/tmp/spooky-verify-" + UUID().uuidString.lowercased())

        try FileManager.default.createDirectory(
            at: directory,
            withIntermediateDirectories: false,
            attributes: [.posixPermissions: 0o700]
        )

        defer { try? FileManager.default.removeItem(at: directory) }

        guard let source = WrapperResourceProvider.url else {
            throw RemoteConnectionError(.deployment)
        }

        let wrapper = directory.appendingPathComponent("callback")
        try FileManager.default.copyItem(at: source, to: wrapper)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: wrapper.path)

        // 包装器按调用名区分模式，gpg 入口是指向它的链接；Git 直接执行这个程序，路径不经 shell
        let program = wrapper.path + "-gpg"
        try FileManager.default.createSymbolicLink(atPath: program, withDestinationPath: wrapper.path)

        return try await body(["-c", "gpg.program=" + program])
    }
}

// MARK: - Tag Signatures

extension RepositoryReferences {
    /// 校验标签的签名；轻量标签与没有签名的附注标签都记为没有签名。
    ///
    /// - Parameter reference: 完整引用名，如 `refs/tags/v1.0`。
    public func signature(ofTag reference: String) async throws -> CommitSignature {
        guard
            reference.hasPrefix("refs/tags/"),
            !reference.unicodeScalars.contains(where: { $0.properties.generalCategory == .control })
        else { throw RepositoryReadError.invalidQuery }

        // 签名无效或无法校验时 verify-tag 以 1 退出，结果写在标准错误里
        let result = try await SignatureVerification.run(on: runner) { options in
            try await runner.execute(options + ["verify-tag", "--raw", "--", reference], acceptedExitCodes: [0, 1])
        }

        return TagVerification.parse(result)
    }
}
