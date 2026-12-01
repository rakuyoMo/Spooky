import Foundation

// MARK: - CryptoAndRandomError

/// 平台加密、随机数或压缩能力失败时的领域错误。
package enum CryptoAndRandomError: Error, Sendable, Equatable {
    /// 系统无法生成所需长度的密码学安全随机字节。
    case randomGenerationFailed

    /// 压缩流已损坏或无法完成解压。
    case decompressionFailed
}

// MARK: - RawDeflateInflater

/// 按块解开原始 Deflate 流的解压器，实例不跨任务共享。
package protocol RawDeflateInflater: AnyObject {
    /// 解开新到达的一段压缩字节并返回解出的明文。
    func inflate(_ data: Data) throws -> Data
}

// MARK: - CryptoAndRandomPort

/// 领域层与引擎层共用的摘要、安全随机、原始 Deflate 解压与正则校验端口。
package protocol CryptoAndRandomPort: RegexValidator, Sendable {
    /// 依次对多段字节计算 SHA-256 摘要，返回 32 字节原始结果。
    func sha256(_ chunks: [Data]) -> Data

    /// 生成指定长度的密码学安全随机字节。
    func randomBytes(count: Int) throws -> Data

    /// 创建独立的原始 Deflate 流解压器。
    func makeRawDeflateInflater() -> any RawDeflateInflater
}

extension CryptoAndRandomPort {
    /// 计算单段数据的 SHA-256 摘要。
    package func sha256(_ data: Data) -> Data {
        sha256([data])
    }

    /// 计算多段数据的 SHA-256 摘要并编码为小写十六进制字符串。
    package func sha256Hex(_ chunks: [Data]) -> String {
        let digits = Array("0123456789abcdef".utf8)
        let digest = sha256(chunks)
        var bytes: [UInt8] = []
        bytes.reserveCapacity(digest.count * 2)

        for byte in digest {
            bytes.append(digits[Int(byte >> 4)])
            bytes.append(digits[Int(byte & 0x0F)])
        }

        return String(decoding: bytes, as: UTF8.self)
    }

    /// 计算单段数据的 SHA-256 摘要并编码为小写十六进制字符串。
    package func sha256Hex(_ data: Data) -> String {
        sha256Hex([data])
    }
}
