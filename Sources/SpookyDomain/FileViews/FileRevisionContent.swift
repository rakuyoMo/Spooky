import Foundation
import SpookyCoreBindings

// MARK: - FileRevisionContent

/// 某个版本中一个文件的原文，内容取自仓库所在机器上的 Git 输出。
public struct FileRevisionContent: Sendable, Equatable {
    /// 树中存储的路径；版本中没有这个文件时是请求的路径。
    public let path: String

    /// 文件的原始字节；版本中没有这个文件或是子模块时为 nil。
    public let data: Data?

    /// 不能以文本显示的原因，nil 表示可以显示。
    public let unavailable: FileUnavailableReason?

    /// 用于显示的各行，按换行符切分。
    public let lines: [String]

    /// 解码后的完整源串，保留 CR 与末尾 LF，供原文和 Blame 共用复制映射。
    public var source: String {
        data.map { String(decoding: $0, as: UTF8.self) } ?? ""
    }

    /// 转换为 Rust FFI 文件原文及紧凑行缓冲结构。
    package var ffiValue: FfiFileRevisionContent {
        let encoded = Self.encodeLines(lines)

        return FfiFileRevisionContent(
            path: path,
            data: data,
            unavailable: unavailable?.ffiValue,
            lines: encoded
        )
    }

    /// 构造文件原文模型。
    public init(
        path: String,
        data: Data?,
        unavailable: FileUnavailableReason?,
        lines: [String]
    ) {
        self.path = path
        self.data = data
        self.unavailable = unavailable
        self.lines = lines
    }

    /// 从 Rust FFI 文件原文及紧凑行缓冲单遍解码构造领域模型。
    package init(ffi: FfiFileRevisionContent) {
        self.init(
            path: ffi.path,
            data: ffi.data,
            unavailable: ffi.unavailable.map(FileUnavailableReason.init(ffi:)),
            lines: Self.decodeLines(from: ffi.lines)
        )
    }

    /// 单遍按 `lineLengths` 从紧凑拼接缓冲区切分出逐行显示字符串，避免跨 FFI 逐行分配。
    package static func decodeLines(from flat: FfiFlatTextLines) -> [String] {
        guard !flat.lineLengths.isEmpty else {
            return []
        }

        return flat.bytes.withUnsafeBytes { buffer in
            guard let base = buffer.baseAddress else {
                return flat.lineLengths.map { _ in "" }
            }

            var decoded: [String] = []
            decoded.reserveCapacity(flat.lineLengths.count)
            var cursor = 0

            for rawLength in flat.lineLengths {
                let length = Int(rawLength)

                guard length > 0, cursor + length <= buffer.count else {
                    decoded.append("")
                    cursor += length
                    continue
                }

                let slice = UnsafeRawBufferPointer(start: base + cursor, count: length)
                decoded.append(String(decoding: slice, as: UTF8.self))
                cursor += length
            }

            return decoded
        }
    }

    /// 将显示行数组打包为 Rust `FfiFlatTextLines` 紧凑缓冲。
    package static func encodeLines(_ lines: [String]) -> FfiFlatTextLines {
        guard !lines.isEmpty else {
            return FfiFlatTextLines(bytes: Data(), lineLengths: [])
        }

        var bytes = Data()
        var lengths: [UInt32] = []
        lengths.reserveCapacity(lines.count)

        for line in lines {
            let utf8 = Data(line.utf8)
            bytes.append(utf8)
            lengths.append(UInt32(truncatingIfNeeded: utf8.count))
        }

        return FfiFlatTextLines(bytes: bytes, lineLengths: lengths)
    }

    /// 按换行字节切分内容；最后的换行不产生空行。
    public static func displayLines(_ data: Data) -> [String] {
        decodeLines(from: fileViewsDisplayLines(data: data))
    }

    /// 一行的显示形式：保留 CR，将文本排版当成换行的字符换成替代符。
    public static func displayLine(_ line: String) -> String {
        fileViewsDisplayLine(line: line)
    }
}
