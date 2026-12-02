import CryptoKit
import Foundation
import Security
import SpookyDomain

// MARK: - AppleCryptoAndRandom

/// 使用 Apple 平台框架实现领域层的摘要、安全随机、Deflate 解压与正则校验端口。
package struct AppleCryptoAndRandom: CryptoAndRandomPort {
    /// 创建 Apple 平台加密与随机端口实例。
    package init() { }

    /// 使用 CryptoKit 增量计算 SHA-256 摘要。
    package func sha256(_ chunks: [Data]) -> Data {
        var hasher = SHA256()

        for chunk in chunks {
            hasher.update(data: chunk)
        }

        return Data(hasher.finalize())
    }

    /// 使用系统安全随机源生成指定长度的随机字节。
    package func randomBytes(count: Int) throws -> Data {
        guard count > 0 else {
            return Data()
        }

        var bytes = [UInt8](repeating: 0, count: count)
        let status = SecRandomCopyBytes(kSecRandomDefault, count, &bytes)

        guard status == errSecSuccess else {
            throw CryptoAndRandomError.randomGenerationFailed
        }

        return Data(bytes)
    }

    /// 使用 Compression 框架创建原始 Deflate 流解压器。
    package func makeRawDeflateInflater() -> any RawDeflateInflater {
        RemoteCommandChannel.Inflater()
    }

    /// 使用 POSIX 正则编译器按 Git 规则校验模式。
    package func accepts(_ pattern: String, extended: Bool) -> Bool {
        POSIXRegexValidator().accepts(pattern, extended: extended)
    }
}

// MARK: - RemoteCommandChannel.Inflater + RawDeflateInflater

extension RemoteCommandChannel.Inflater: RawDeflateInflater { }
