import Foundation
import SpookyCoreBindings

// MARK: - LFSPointer

/// Git LFS v1 指针文件解析结果，包含对象的 SHA-256 摘要与原始字节数。
///
/// 遵循 Git LFS Pointer Specification v1：以固定版本行开头，每行一个键值，必须提供 `oid` 与 `size`。
public struct LFSPointer: Sendable, Equatable {
    /// Git LFS v1 指针规范要求的首行版本声明。
    public static let versionLine = "version https://git-lfs.github.com/spec/v1"

    /// Git LFS 指针文件的字节数上限；超过此大小的内容不是指针文件。
    public static let maxByteCount = 1024

    /// 64 位小写十六进制 SHA-256 对象摘要，不含 `sha256:` 前缀。
    public let oid: String

    /// 原始对象的字节数，始终非负。
    public let size: Int64

    /// 对象在 LFS `objects/` 存储目录下的相对路径，形如 `ab/cd/abcd…`。
    public var objectRelativePath: String {
        let first = oid.prefix(2)
        let second = oid.dropFirst(2).prefix(2)
        return "\(first)/\(second)/\(oid)"
    }

    /// 按已校验的摘要与字节数创建指针；摘要格式或大小不合法时返回 nil。
    ///
    /// - Parameters:
    ///   - oid: 64 位小写十六进制 SHA-256 摘要。
    ///   - size: 原始对象的字节数，必须大于等于 0。
    public init?(oid: String, size: Int64) {
        guard size >= 0, ffiIsValidLfsOid(oid: oid) else {
            return nil
        }

        self.oid = oid
        self.size = size
    }

    /// 从 Rust FFI 指针记录构造已校验的指针值。
    fileprivate init?(ffi pointer: FfiLfsPointer) {
        guard let size = Int64(exactly: pointer.size) else {
            return nil
        }

        oid = pointer.oid
        self.size = size
    }

    /// 从原始字节解析 Git LFS 指针；空数据、含 NUL、超过上限或格式不符合规范时返回 nil。
    ///
    /// - Parameter data: 待解析的文件字节。
    /// - Returns: 合法的指针对象；否则返回 nil。
    public static func parse(_ data: Data) -> Self? {
        ffiParseLfsPointer(data: data).flatMap(Self.init(ffi:))
    }

    /// 从按行拆分的字节序列解析 Git LFS 指针，供 Diff 块按侧还原内容时使用。
    ///
    /// - Parameter lines: 不含 LF 的逐行内容，可带末尾 CR。
    /// - Returns: 合法的指针对象；否则返回 nil。
    public static func parse(lines: [Data]) -> Self? {
        ffiParseLfsPointerLines(lines: lines).flatMap(Self.init(ffi:))
    }
}

// MARK: - DiffFile + LFSPointer

extension DiffFile {
    /// 文件段是否为 Git LFS 指针文本的变更；非二进制、单块非组合补丁且两侧均符合指针或空侧规范时返回两侧指针。
    public var lfsPointers: (old: LFSPointer?, new: LFSPointer?)? {
        guard
            !isBinary,
            hunks.count == 1,
            let hunk = hunks.first,
            hunk.combinedRanges == nil,
            hunk.oldStart <= 1,
            hunk.newStart <= 1,
            hunk.lines.count <= LFSPointer.maxByteCount * 2
        else {
            return nil
        }

        let prefixes = Data(hunk.lines.map(\.prefix))
        let lines = hunk.lines.map(\.content)

        guard
            let pointers = ffiParseDiffLfsPointers(
                oldStart: Int64(hunk.oldStart),
                newStart: Int64(hunk.newStart),
                prefixes: prefixes,
                lines: lines
            )
        else {
            return nil
        }

        let oldPointer = pointers.old.flatMap(LFSPointer.init(ffi:))
        let newPointer = pointers.new.flatMap(LFSPointer.init(ffi:))

        guard oldPointer != nil || newPointer != nil else {
            return nil
        }

        return (oldPointer, newPointer)
    }

    /// 文件段是否为 Git LFS 指针文本的变更。
    public var isLFSPointerDiff: Bool {
        lfsPointers != nil
    }
}
