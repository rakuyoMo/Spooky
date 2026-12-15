import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Compression

extension RemoteCommandChannel {
    /// 就绪帧的能力标志里表示 B 能压缩的一位。
    static let compressionCapability: UInt8 = 1

    /// 往返时间不短于这个值时要求压缩输出：回环与有线局域网的往返比它短，在那里压缩只会更慢。
    static let compressionRoundTrip = Duration.milliseconds(3)

    /// 量往返时间时发的探测次数，取最短的一次。
    static let probeCount = 3

    /// 经通道的请求是否要求 B 压缩标准输出。
    ///
    /// - Parameters:
    ///   - roundTrip: 量到的最短往返时间；没有量时为 nil。
    ///   - capable: B 能否压缩。
    ///   - mode: 压缩的设置。
    static func compressesOutput(
        roundTrip: Duration?,
        capable: Bool,
        mode: SSHConfiguration.OutputCompression
    ) -> Bool {
        guard capable else { return false }

        switch mode {
        case .automatic:
            guard let roundTrip else { return false }
            return roundTrip >= compressionRoundTrip

        case .always:
            return true

        case .never:
            return false
        }
    }
}

// MARK: - RemoteCommandChannel.Inflater

extension RemoteCommandChannel {
    /// 解开一个请求的压缩输出：B 为这个请求压缩的各块连起来是一条 raw deflate 流，每块以同步刷新结尾，
    /// 喂进一整块就能解出这一块的全部内容。
    ///
    /// 只在发起请求的任务里使用，不跨任务共享。
    final class Inflater {
        /// 压缩流解不开，通道的字节流已经错乱。
        struct Failure: Error { }

        /// 跨分片维护解压上下文的 Rust raw deflate 解压器。
        private let inflater = FfiRawDeflateInflater()

        /// 建立基于 Rust `flate2` 的 raw deflate 解压流。
        init() { }

        /// 解开压缩流里新到的一段。
        ///
        /// - Parameter data: 压缩流里新到的字节，不必是 B 发出的一整块。
        /// - Returns: 解出的内容。
        /// - Throws: 内容解不开时抛出 ``Failure``。
        func inflate(_ data: Data) throws -> Data {
            do {
                return try inflater.inflate(data: data)
            } catch {
                throw Failure()
            }
        }
    }
}
