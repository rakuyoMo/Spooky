import Foundation
import SpookyCoreBindings

// MARK: - InlineDiff

/// 块内修改行的单词级比较：删除行与新增行成对比较，找出两行中改动的部分，供 Diff 给它们铺上高亮底色。
///
/// 一行先切成单词、连续空白与其它单个字符，再按最短编辑脚本比较两行的切分结果。
public enum InlineDiff {
    /// 一个块中各修改行需要高亮的范围。
    ///
    /// 被上下文行隔开的每段连续改动是一组：组内删除行与新增行数目相同时按顺序一一配对比较，数目不同的组不高亮。
    ///
    /// - Parameter hunk: 已解析的块。
    /// - Returns: 键是块内行序号，值是升序、互不重叠的范围，偏移按 UTF-16 计；没有高亮的行不在其中。
    public static func ranges(in hunk: DiffHunk) -> [Int: [Range<Int>]] {
        let ffiLines = hunk.lines.map { line in
            // 非增删行仅用作改动组分隔符，传入空 Data 跳过上下文行字节跨 FFI 拷贝。
            let content = line.isChange ? line.content : Data()

            return FfiInlineDiffHunkLine(
                id: Int64(line.id),
                prefix: line.prefix,
                content: content
            )
        }

        let computed = SpookyCoreBindings.inlineDiffRanges(lines: ffiLines)
        var result: [Int: [Range<Int>]] = [:]
        result.reserveCapacity(computed.count)

        for item in computed {
            // UniFFI 生成的字段写作 lineId，格式化的缩写规则不能改动这一行
            // swiftformat:disable:next acronyms
            result[Int(item.lineId)] = item.ranges.map {
                Int($0.start) ..< Int($0.end)
            }
        }

        return result
    }

    /// 比较一对删除行与新增行。
    ///
    /// - Parameters:
    ///   - deleted: 删除行的文字，不含 Diff 前缀。
    ///   - added: 新增行的文字。
    /// - Returns: 两行各自改动的部分，偏移按 UTF-16 计；任一行超过长度上限或改动比例上限时为空。
    package static func compare(
        deleted: String,
        added: String
    ) -> (deleted: [Range<Int>], added: [Range<Int>])? {
        guard let pair = SpookyCoreBindings.inlineDiffCompare(deleted: deleted, added: added) else {
            return nil
        }

        let deletedRanges = pair.deleted.map { Int($0.start) ..< Int($0.end) }
        let addedRanges = pair.added.map { Int($0.start) ..< Int($0.end) }

        return (deleted: deletedRanges, added: addedRanges)
    }

    /// 把一行切成单词、连续空白与其它单个字符。
    ///
    /// 单词由字母、数字、组合标记与连接标点连成，中文等没有空格分隔的文字连成一个单词；
    /// emoji 与标点按字素簇各自成段，不会从中间切开。
    ///
    /// - Parameter line: 不含换行符的一行文字。
    /// - Returns: 依次覆盖整行的各段。
    package static func tokens(of line: String) -> [Token] {
        let ffiTokens = SpookyCoreBindings.inlineDiffTokens(line: line)
        let utf8 = line.utf8
        var cursor = utf8.startIndex
        var cursorOffset = 0
        var tokens: [Token] = []
        tokens.reserveCapacity(ffiTokens.count)

        for token in ffiTokens {
            let byteStart = Int(token.byteStart)
            let byteLen = Int(token.byteLen)

            guard byteStart >= cursorOffset else {
                return []
            }

            // 顺序推进 UTF-8 索引，避免每次从行首线性扫描偏移。
            if byteStart != cursorOffset {
                guard let nextCursor = utf8.index(cursor, offsetBy: byteStart - cursorOffset, limitedBy: utf8.endIndex) else {
                    return []
                }

                cursor = nextCursor
                cursorOffset = byteStart
            }

            guard let end = utf8.index(cursor, offsetBy: byteLen, limitedBy: utf8.endIndex) else {
                return []
            }

            let text = line[cursor ..< end]

            cursor = end
            cursorOffset = byteStart + byteLen

            tokens.append(
                Token(
                    text: text,
                    range: Int(token.utf16Start) ..< Int(token.utf16End),
                    length: Int(token.graphemeLen)
                )
            )
        }

        return tokens
    }
}

// MARK: InlineDiff.Token

extension InlineDiff {
    /// 切分出的一段文字与它在行中的位置。
    package struct Token {
        /// 这一段的文字，比较时按 Unicode 标准等价判断相同。
        package let text: Substring

        /// 在行中的范围，按 UTF-16 计。
        package let range: Range<Int>

        /// 字素簇个数，用于计算改动比例。
        package let length: Int
    }
}
