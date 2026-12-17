import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RustCryptoAndRandom

/// 使用 Rust 核心能力实现领域层的摘要、安全随机、原始 Deflate 解压与正则校验端口。
package struct RustCryptoAndRandom: CryptoAndRandomPort {
    /// 可选的平台正则校验器；未传入时使用 Foundation 正则校验。
    private let regexValidator: (any RegexValidator)?

    /// 创建 Rust 平台加密与随机端口实例。
    ///
    /// - Parameter regexValidator: 可选的平台正则校验器。
    package init(regexValidator: (any RegexValidator)? = nil) {
        self.regexValidator = regexValidator
    }

    /// 使用 Rust SHA-256 引擎增量计算多段数据的摘要。
    package func sha256(_ chunks: [Data]) -> Data {
        foundationSha256Chunks(chunks: chunks)
    }

    /// 使用 Rust 系统安全随机源生成指定长度的随机字节。
    package func randomBytes(count: Int) throws -> Data {
        guard count > 0 else {
            return Data()
        }

        guard let byteCount = UInt32(exactly: count) else {
            throw CryptoAndRandomError.randomGenerationFailed
        }

        do {
            return try foundationRandomBytes(count: byteCount)
        } catch {
            throw CryptoAndRandomError.randomGenerationFailed
        }
    }

    /// 使用 Rust `flate2` 创建独立的原始 Deflate 流解压器。
    package func makeRawDeflateInflater() -> any RawDeflateInflater {
        RustRawDeflateInflater()
    }

    /// 按注入的校验器或 Foundation 正则表达式判断模式是否合法。
    package func accepts(_ pattern: String, extended: Bool) -> Bool {
        if let regexValidator {
            return regexValidator.accepts(pattern, extended: extended)
        }

        return (try? NSRegularExpression(pattern: pattern, options: [.caseInsensitive])) != nil
    }
}

// MARK: - RustRawDeflateInflater

/// 包装 Rust `FfiRawDeflateInflater` 并统一映射解压错误为领域错误。
private final class RustRawDeflateInflater: RawDeflateInflater {
    /// 跨分片维护状态的底层 Rust 解压器。
    private let inflater = FfiRawDeflateInflater()

    /// 解开新到达的一段原始 Deflate 分片并返回解出的明文字节。
    func inflate(_ data: Data) throws -> Data {
        do {
            return try inflater.inflate(data: data)
        } catch {
            throw CryptoAndRandomError.decompressionFailed
        }
    }
}
