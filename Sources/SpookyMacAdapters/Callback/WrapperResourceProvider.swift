import CryptoKit
import Foundation
import SpookyDomain

/// 本机回调、签名校验与服务器会话使用同一份包装器资源。
enum WrapperResourceProvider {
    /// 内容与按内容摘要生成的远端版本化文件名。
    typealias Resource = (source: Data, filename: String)

    /// 包装器文件名的前缀，后接内容摘要。
    static let prefix = "spooky-remote-v1-"

    /// 本机安装包装器时直接拷贝原文件。
    static var url: URL? {
        Bundle.module.url(forResource: "spooky-remote", withExtension: "pl")
    }

    /// 服务器按内容寻址，升级时可保留旧会话仍在使用的版本。
    static func load() -> Resource? {
        guard let url, let source = try? Data(contentsOf: url) else {
            return nil
        }

        let version = SHA256.hash(data: source).map { String(format: "%02x", $0) }.joined()
        return (source, prefix + String(version.prefix(16)))
    }
}
