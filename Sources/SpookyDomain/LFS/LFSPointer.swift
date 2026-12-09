import Foundation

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
        guard Self.isValidOID(oid), size >= 0 else {
            return nil
        }

        self.oid = oid
        self.size = size
    }

    /// 从原始字节解析 Git LFS 指针；空数据、含 NUL、超过上限或格式不符合规范时返回 nil。
    ///
    /// - Parameter data: 待解析的文件字节。
    /// - Returns: 合法的指针对象；否则返回 nil。
    public static func parse(_ data: Data) -> Self? {
        guard !data.isEmpty, data.count <= maxByteCount, !data.contains(0) else {
            return nil
        }

        // 去掉单个末尾换行，兼容 LF 与 CRLF 行尾。
        var body = data

        if body.last == 10 {
            body = body.dropLast()
        }

        let lines = body.split(separator: 10, omittingEmptySubsequences: false).map { Data($0) }
        return parse(lines: lines)
    }

    /// 从按行拆分的字节序列解析 Git LFS 指针，供 Diff 块按侧还原内容时使用。
    ///
    /// - Parameter lines: 不含 LF 的逐行内容，可带末尾 CR。
    /// - Returns: 合法的指针对象；否则返回 nil。
    public static func parse(lines: [Data]) -> Self? {
        guard lines.count >= 3 else {
            return nil
        }

        // 限制总字节数，避免把普通文本文件误判为指针。
        let totalBytes = lines.reduce(0) { $0 + $1.count + 1 }

        guard totalBytes <= maxByteCount else {
            return nil
        }

        guard let firstLine = utf8Line(lines[0]), firstLine == versionLine else {
            return nil
        }

        var seenKeys: Set<String> = ["version"]
        var oid: String? = nil
        var size: Int64? = nil

        // 逐行校验键值格式，不允许重复键或非法空白。
        for rawLine in lines.dropFirst() {
            guard
                let line = utf8Line(rawLine),
                let space = line.firstIndex(of: " ")
            else {
                return nil
            }

            let key = String(line[..<space])
            let value = String(line[line.index(after: space)...])

            guard
                isValidKey(key),
                !value.isEmpty,
                !value.contains(where: \.isWhitespace),
                seenKeys.insert(key).inserted
            else {
                return nil
            }

            if key == "oid" {
                guard value.hasPrefix("sha256:") else {
                    return nil
                }

                let digest = String(value.dropFirst(7))

                guard isValidOID(digest) else {
                    return nil
                }

                oid = digest
            } else if key == "size" {
                guard let parsed = parseSize(value) else {
                    return nil
                }

                size = parsed
            }
        }

        guard let oid, let size else {
            return nil
        }

        return Self(oid: oid, size: size)
    }

    /// 将单行原始字节解码为 UTF-8 字符串，并去掉可能存在的末尾 CR。
    private static func utf8Line(_ data: Data) -> String? {
        guard !data.contains(0) else {
            return nil
        }

        let trimmed = data.last == 13 ? Data(data.dropLast()) : data
        return String(data: trimmed, encoding: .utf8)
    }

    /// 校验摘要是否是 64 位小写十六进制字符串，防止拼装存储路径时出现非法字符。
    private static func isValidOID(_ oid: String) -> Bool {
        oid.utf8.count == 64 && oid.utf8.allSatisfy { byte in
            (48 ... 57).contains(byte) || (97 ... 102).contains(byte)
        }
    }

    /// 校验指针键名是否只包含规范允许的 ASCII 小写字母、数字、点号与连字符。
    private static func isValidKey(_ key: String) -> Bool {
        !key.isEmpty && key.utf8.allSatisfy { byte in
            (97 ... 122).contains(byte)
                || (48 ... 57).contains(byte)
                || byte == 46
                || byte == 45
        }
    }

    /// 将纯 ASCII 十进制数字解析为非负字节数。
    private static func parseSize(_ text: String) -> Int64? {
        guard !text.isEmpty, text.utf8.allSatisfy({ (48 ... 57).contains($0) }) else {
            return nil
        }

        return Int64(text)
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
            hunk.newStart <= 1
        else {
            return nil
        }

        // 从单个补丁块分别还原旧侧与新侧的完整行序列。
        var oldLines: [Data] = []
        var newLines: [Data] = []

        for line in hunk.lines {
            if line.prefix != 43 {
                oldLines.append(line.content)
            }

            if line.prefix != 45 {
                newLines.append(line.content)
            }
        }

        // 空侧必须对应零起始行号，非空侧必须严格符合 Git LFS 指针格式。
        let oldPointer: LFSPointer?

        if oldLines.isEmpty {
            guard hunk.oldStart == 0 else {
                return nil
            }

            oldPointer = nil
        } else {
            guard let parsed = LFSPointer.parse(lines: oldLines) else {
                return nil
            }

            oldPointer = parsed
        }

        let newPointer: LFSPointer?

        if newLines.isEmpty {
            guard hunk.newStart == 0 else {
                return nil
            }

            newPointer = nil
        } else {
            guard let parsed = LFSPointer.parse(lines: newLines) else {
                return nil
            }

            newPointer = parsed
        }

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
