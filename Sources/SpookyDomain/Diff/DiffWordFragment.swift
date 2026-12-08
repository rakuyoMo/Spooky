import Foundation

// MARK: - DiffWordFragment

/// 两栏视图里修改组的一个词级片段落在一行里的部分，供两栏按片段的种类给这些字铺上底色。
///
/// 一组的两侧各自把组内的行按换行连起来切成词，按词求最长公共子序列；两段相同部分之间的不同部分是一个片段。
/// 片段可以跨行，落到各行时按行拆开，换行本身不算片段。
public struct DiffWordFragment: Sendable, Equatable {
    /// 片段的种类，按它选配色。
    public enum Kind: Sendable {
        /// 两段相同部分之间只有旧版一侧有内容。
        case deletion

        /// 两段相同部分之间只有新版一侧有内容。
        case addition

        /// 两段相同部分之间两侧都有内容，两侧各一段。
        case modification
    }

    /// 一组里任一侧切出的段数超过这个值时，整组不做逐词比较，按整行着色。
    ///
    /// 求最长公共子序列的耗时随段数与不同的段数之积增长，两侧完全不同时随段数平方增长；
    /// 每侧 3000 段约是一百多行代码，最坏时在 debug 构建下约耗时 0.2 秒。
    private static let maximumTokens = 3000

    /// 片段的种类。
    public let kind: Kind

    /// 在所属行原文中的范围，不含补丁前缀，偏移按 UTF-16 计。
    public let range: Range<Int>

    /// 一个普通补丁块里各修改组的词级片段。
    ///
    /// 分组取 `DiffHunkSegment.segments(in:)` 的修改组；纯删除、纯新增的组，两侧没有一段相同的修改组，以及无换行提示，都没有词级片段。
    ///
    /// - Parameter hunk: 已解析的普通补丁块。
    /// - Returns: 键是块内行序号，值是升序、互不相接的片段；没有词级片段的行不在其中。
    public static func fragments(in hunk: DiffHunk) -> [Int: [Self]] {
        let rows = DiffDisplayLine.rows(in: hunk)
        var result: [Int: [Self]] = [:]

        for segment in DiffHunkSegment.segments(in: rows) where segment.kind == .modification {
            // 无换行提示不是原文，不参与比较
            let old = rows[segment.old].filter { !$0.isNotice }
            let new = rows[segment.new].filter { !$0.isNotice }

            compare(tokens(of: old), tokens(of: new), into: &result)
        }

        return result
    }
}

// MARK: - Private

extension DiffWordFragment {
    /// 逐词比较一个修改组的两侧，把每个片段按行拆开写进结果。
    ///
    /// - Parameters:
    ///   - old: 旧版一侧切出的段。
    ///   - new: 新版一侧切出的段。
    ///   - result: 按块内行序号存放的词级片段。
    private static func compare(_ old: [Token], _ new: [Token], into result: inout [Int: [Self]]) {
        // 组太大时不比较，整组按整行着色
        guard old.count <= maximumTokens, new.count <= maximumTokens else {
            return
        }

        // 标出两侧不在最长公共子序列里的段
        var removed = Array(repeating: false, count: old.count)
        var inserted = Array(repeating: false, count: new.count)

        for change in new.map(\.text).difference(from: old.map(\.text)) {
            switch change {
            case .remove(let offset, _, _):
                removed[offset] = true

            case .insert(let offset, _, _):
                inserted[offset] = true
            }
        }

        // 两侧没有一段相同时，唯一的片段盖满整组；这时取 JetBrains IDE 的规则不给词级片段，整组按整行着色
        guard removed.contains(false) else {
            return
        }

        // 两侧一起往后走：相同的段两侧各跳过一个，其余的是两段相同部分之间的一个片段
        var oldIndex = 0
        var newIndex = 0

        while oldIndex < old.count || newIndex < new.count {
            let common =
                oldIndex < old.count
                    && newIndex < new.count
                    && !removed[oldIndex]
                    && !inserted[newIndex]

            if common {
                oldIndex += 1
                newIndex += 1
                continue
            }

            let oldEnd = removed[oldIndex...].firstIndex(of: false) ?? old.count
            let newEnd = inserted[newIndex...].firstIndex(of: false) ?? new.count

            record(old[oldIndex ..< oldEnd], new[newIndex ..< newEnd], into: &result)
            oldIndex = oldEnd
            newIndex = newEnd
        }
    }

    /// 按两侧有没有内容定下一个片段的种类，把它在两侧的部分按行写进结果。
    ///
    /// - Parameters:
    ///   - old: 片段在旧版一侧的段，可以为空。
    ///   - new: 片段在新版一侧的段，可以为空。
    ///   - result: 按块内行序号存放的词级片段。
    private static func record(
        _ old: ArraySlice<Token>,
        _ new: ArraySlice<Token>,
        into result: inout [Int: [Self]]
    ) {
        // 换行不算内容：一侧只有换行时，这个片段只属于另一侧
        let oldChanged = old.contains { !$0.range.isEmpty }
        let newChanged = new.contains { !$0.range.isEmpty }

        guard oldChanged || newChanged else {
            return
        }

        let kind: Kind =
            if oldChanged, newChanged {
                .modification
            } else if oldChanged {
                .deletion
            } else {
                .addition
            }

        for side in [old, new] {
            // 换行的范围为空，不落到任何一行；片段在一行里的各段首尾相接，合成一个范围
            let lines = Dictionary(grouping: side.filter { !$0.range.isEmpty }, by: \.line)

            for (line, tokens) in lines {
                guard let first = tokens.first, let last = tokens.last else { continue }

                let range = first.range.lowerBound ..< last.range.upperBound
                result[line, default: []].append(Self(kind: kind, range: range))
            }
        }
    }

    /// 把组内一侧的行切成段，相邻两行之间插入一个换行。
    ///
    /// - Parameter lines: 组内一侧的显示行，不含无换行提示。
    /// - Returns: 按行的顺序排列的各段。
    private static func tokens(of lines: [DiffDisplayLine]) -> [Token] {
        var result: [Token] = []

        for (index, line) in lines.enumerated() {
            // 换行记在它后面那一行，范围为空
            if index > 0 {
                result.append(Token(text: "\n", line: line.lineID, range: 0 ..< 0))
            }

            result += tokens(of: line.source, line: line.lineID)
        }

        return result
    }

    /// 把一行切成词、连续空白与其它单个字符。
    ///
    /// 连续的字母、数字与下划线是一个词，汉字、假名等不用空格分词的文字每个字单独一个词；按字素簇切分，emoji 等不会从中间切开。
    ///
    /// - Parameters:
    ///   - source: 一行原文，不含换行。
    ///   - line: 这一行的块内行序号。
    /// - Returns: 依次覆盖整行的各段。
    private static func tokens(of source: String, line: Int) -> [Token] {
        var result: [Token] = []
        var start = source.startIndex
        var offset = 0
        var kind: TokenKind? = nil

        // 写入从 start 到 end 的一段，下一段从 end 开始
        func append(upTo end: String.Index) {
            let text = source[start ..< end]
            let units = text.utf16.count

            result.append(Token(text: text, line: line, range: offset ..< offset + units))
            offset += units
        }

        for index in source.indices {
            let next = TokenKind(source[index])

            // 词与空白延续到类别改变为止，不用空格分词的文字与其它字符各自成段
            if let kind, next == kind, kind == .word || kind == .whitespace {
                continue
            }

            if kind != nil {
                append(upTo: index)
            }

            start = index
            kind = next
        }

        if kind != nil {
            append(upTo: source.endIndex)
        }

        return result
    }
}

// MARK: DiffWordFragment.Token

extension DiffWordFragment {
    /// 组内一侧切出的一段：一个词、一段空白、一个其它字符，或两行之间的换行。
    private struct Token {
        /// 比较用的文字，按 Unicode 标准等价判断相同；两行之间的换行是 “\n”，行内的段不含换行。
        let text: Substring

        /// 所属行的块内行序号。
        let line: Int

        /// 在所属行原文中的范围，偏移按 UTF-16 计；换行的范围为空。
        let range: Range<Int>
    }
}

// MARK: DiffWordFragment.TokenKind

extension DiffWordFragment {
    /// 切分一行时字符的类别，按字素簇的第一个码位判断。
    private enum TokenKind {
        /// 字母、数字与下划线。
        case word

        /// 空格、制表符、回车等空白。
        case whitespace

        /// 词与词之间不用空格隔开的文字，每个字单独成段。
        ///
        /// 分法取 JetBrains IDE 的逐词比较：汉字、假名、泰文、爪哇文与基本多文种平面以外的字母；
        /// 谚文按空格分词，与拉丁字母一样连成词。
        case continuousScript

        /// 标点、符号与 emoji 等其它字符。
        case other

        /// 假名、泰文与爪哇文所在的码位区间；汉字由 Unicode 的 Ideographic 属性认出。
        ///
        /// 依次是泰文、平假名与片假名、片假名语音扩展、爪哇文与半角片假名。
        private static let continuousScripts: [ClosedRange<UInt32>] = [
            0x0E00 ... 0x0E7F,
            0x3040 ... 0x30FF,
            0x31F0 ... 0x31FF,
            0xA980 ... 0xA9DF,
            0xFF66 ... 0xFF9F,
        ]

        /// 判断一个字素簇的类别。
        init(_ character: Character) {
            guard let scalar = character.unicodeScalars.first else {
                self = .other
                return
            }

            let properties = scalar.properties

            if properties.isWhitespace {
                self = .whitespace
                return
            }

            let isContinuous =
                properties.isIdeographic
                    || Self.continuousScripts.contains { $0.contains(scalar.value) }
                    || (scalar.value > 0xFFFF && properties.isAlphabetic)

            if isContinuous {
                self = .continuousScript
                return
            }

            let isWord =
                properties.isAlphabetic
                    || properties.generalCategory == .decimalNumber
                    || character == "_"

            self = isWord ? .word : .other
        }
    }
}
