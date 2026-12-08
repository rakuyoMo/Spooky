import Foundation

// MARK: - DiffWordFragment

/// 两栏视图里修改组的一个词级片段落在一行里的部分，供两栏按片段的种类给这些字铺上底色。
///
/// 比较取 JetBrains IDE 默认的逐词比较：一组的两侧各自把组内的行按换行连起来，行有换行时末尾也带上换行；
/// 词与换行按最长公共子序列对上，ASCII 标点只在对上的词旁边逐字比较，空白不参与比较。
/// 一组在两侧对上的换行与行首的词处切成块，每块里两侧连续不同的字是一个片段，两端两侧相同的空白不算在内；
/// 各块的片段依次连起来，两侧都首尾相接的合成一个。片段可以跨行，落到各行时按行拆开，换行本身不算片段。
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

    /// 一组里任一侧的词与换行，或 ASCII 标点，超过这个值时，整组不做逐词比较，按整行着色。
    ///
    /// 求最长公共子序列的耗时随段数与不同的段数之积增长，两侧完全不同时随段数平方增长；
    /// 每侧 3000 段约是四百行代码，最坏时在 debug 构建下约耗时 0.1 秒。
    private static let maximumTokens = 3000

    /// 片段的种类。
    public let kind: Kind

    /// 在所属行原文中的范围，不含补丁前缀，偏移按 UTF-16 计。
    public let range: Range<Int>

    /// 一个普通补丁块里各修改组的词级片段。
    ///
    /// 分组取 `DiffHunkSegment.segments(in:)` 的修改组；纯删除、纯新增的组，
    /// 比较后只剩一个盖满整组两侧的片段的修改组，以及无换行提示，都没有词级片段。
    ///
    /// - Parameter hunk: 已解析的普通补丁块。
    /// - Returns: 键是块内行序号，值是升序、互不相接的片段；没有词级片段的行不在其中。
    public static func fragments(in hunk: DiffHunk) -> [Int: [Self]] {
        let rows = DiffDisplayLine.rows(in: hunk)
        var result: [Int: [Self]] = [:]

        for segment in DiffHunkSegment.segments(in: rows) where segment.kind == .modification {
            compare(Side(rows[segment.old]), Side(rows[segment.new]), into: &result)
        }

        return result
    }
}

// MARK: - Private

extension DiffWordFragment {
    /// 逐词比较一个修改组的两侧，把每个片段按行拆开写进结果。
    ///
    /// - Parameters:
    ///   - old: 组内旧版一侧。
    ///   - new: 组内新版一侧。
    ///   - result: 按块内行序号存放的词级片段。
    private static func compare(_ old: Side, _ new: Side, into result: inout [Int: [Self]]) {
        // 组太大时不比较，整组按整行着色
        let sizes = [
            old.chunks.count,
            new.chunks.count,
            old.glyphs.count { $0.kind == .punctuation },
            new.glyphs.count { $0.kind == .punctuation },
        ]

        guard sizes.allSatisfy({ $0 <= maximumTokens }) else {
            return
        }

        let pairs = matches(old.chunks.map(\.text), new.chunks.map(\.text))
        var rest = pairs[...]
        var fragments: [Span] = []

        // 各块的片段依次连起来，两侧都首尾相接的合成一个
        for block in blocks(old, new, pairs: pairs) {
            let inside = rest.prefix { block.chunks.old.contains($0.old) }
            rest = rest.dropFirst(inside.count)

            for change in changes(in: block, old, new, pairs: inside) {
                if
                    let last = fragments.last,
                    last.old.upperBound == change.old.lowerBound,
                    last.new.upperBound == change.new.lowerBound
                {
                    fragments[fragments.count - 1] = last.joined(with: change)
                } else {
                    fragments.append(change)
                }
            }
        }

        // 只剩一个盖满整组两侧的片段时，取 JetBrains IDE 的规则不给词级片段，整组按整行着色
        guard fragments != [Span(old: old.glyphs.indices, new: new.glyphs.indices)] else {
            return
        }

        for fragment in fragments {
            record(old.glyphs[fragment.old], new.glyphs[fragment.new], into: &result)
        }
    }

    /// 按两侧有没有内容定下一个片段的种类，把它在两侧的部分按行写进结果。
    ///
    /// - Parameters:
    ///   - old: 片段在旧版一侧的字，可以为空。
    ///   - new: 片段在新版一侧的字，可以为空。
    ///   - result: 按块内行序号存放的词级片段。
    private static func record(
        _ old: ArraySlice<Glyph>,
        _ new: ArraySlice<Glyph>,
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
            // 换行的范围为空，不落到任何一行；片段在一行里的各字首尾相接，合成一个范围
            let lines = Dictionary(grouping: side.filter { !$0.range.isEmpty }, by: \.line)

            for (line, glyphs) in lines {
                guard let first = glyphs.first, let last = glyphs.last else { continue }

                let range = first.range.lowerBound ..< last.range.upperBound
                result[line, default: []].append(Self(kind: kind, range: range))
            }
        }
    }

    /// 两列元素的最长公共子序列里一一对上的位置。
    ///
    /// - Parameters:
    ///   - old: 旧版一侧的元素。
    ///   - new: 新版一侧的元素。
    /// - Returns: 对上的两侧位置，两侧都按升序排列。
    private static func matches<Element: Equatable>(
        _ old: [Element],
        _ new: [Element]
    ) -> [(old: Int, new: Int)] {
        var removed = Array(repeating: false, count: old.count)
        var inserted = Array(repeating: false, count: new.count)

        for change in new.difference(from: old) {
            switch change {
            case .remove(let offset, _, _):
                removed[offset] = true

            case .insert(let offset, _, _):
                inserted[offset] = true
            }
        }

        // 两侧不在差异里的元素按顺序一一对上
        let kept = (
            old: old.indices.filter { !removed[$0] },
            new: new.indices.filter { !inserted[$0] }
        )

        return zip(kept.old, kept.new).map { (old: $0, new: $1) }
    }
}

// MARK: - Blocks

extension DiffWordFragment {
    /// 按 JetBrains IDE 的规则把一组切成块。
    ///
    /// 两侧对上的换行处切开，换行留在前一块；两侧对上的词都是行首的词时，在这一行之前切开。
    /// 相邻两块都只靠换行对上、都只差空白，或其中一块没有词时，合成一块。
    ///
    /// - Parameters:
    ///   - old: 组内旧版一侧。
    ///   - new: 组内新版一侧。
    ///   - pairs: 两侧对上的段，按升序排列。
    /// - Returns: 依次覆盖整组两侧的各块。
    private static func blocks(_ old: Side, _ new: Side, pairs: [(old: Int, new: Int)]) -> [Block] {
        var result: [Block] = []
        var pending: Block? = nil
        var last = (old: -1, new: -1)
        var hasEqualWords = false

        // 切出上一个切分点到这个切分点之间的一块，能与待定的块合并时并进去
        func split(atOld end1: Int, new end2: Int) {
            let block = Block(old, new, from: last, to: (end1, end2), hasEqualWords: hasEqualWords)

            guard !block.glyphs.isEmpty else {
                return
            }

            if let current = pending, current.merges(with: block) {
                pending = current.merged(with: block)
            } else {
                result += pending.map { [$0] } ?? []
                pending = block
            }

            last = (end1, end2)
        }

        for pair in pairs {
            if old.chunks[pair.old].isNewline {
                split(atOld: pair.old, new: pair.new)
                hasEqualWords = false
                continue
            }

            if old.isFirstInLine(pair.old), new.isFirstInLine(pair.new) {
                split(atOld: pair.old - 1, new: pair.new - 1)
            }

            hasEqualWords = true
        }

        split(atOld: old.chunks.count, new: new.chunks.count)

        return result + (pending.map { [$0] } ?? [])
    }

    /// 一块里两侧连续不同的字，两端两侧相同的空白与换行剪掉。
    ///
    /// - Parameters:
    ///   - block: 要比较的块。
    ///   - old: 组内旧版一侧。
    ///   - new: 组内新版一侧。
    ///   - pairs: 块内两侧对上的段，按升序排列。
    /// - Returns: 按顺序排列的各片段在两侧的字。
    private static func changes(
        in block: Block,
        _ old: Side,
        _ new: Side,
        pairs: ArraySlice<(old: Int, new: Int)>
    ) -> [Span] {
        let end = Span(
            old: block.glyphs.old.upperBound ..< block.glyphs.old.upperBound,
            new: block.glyphs.new.upperBound ..< block.glyphs.new.upperBound
        )

        var start = (old: block.glyphs.old.lowerBound, new: block.glyphs.new.lowerBound)
        var result: [Span] = []

        // 两侧的这两个字相同，且是空白或换行
        func isSameSpace(_ index1: Int?, _ index2: Int?) -> Bool {
            guard let index1, let index2 else {
                return false
            }

            return old.glyphs[index1].isSpace && old.glyphs[index1].character == new.glyphs[index2].character
        }

        // 相邻两处相同部分之间是一处不同的部分
        for part in equalParts(in: block, old, new, pairs: pairs) + [end] {
            var change = Span(old: start.old ..< part.old.lowerBound, new: start.new ..< part.new.lowerBound)
            start = (part.old.upperBound, part.new.upperBound)

            // 先剪末尾、再剪开头两侧相同的空白与换行
            while isSameSpace(change.old.last, change.new.last) {
                change = Span(old: change.old.dropLast(), new: change.new.dropLast())
            }

            while isSameSpace(change.old.first, change.new.first) {
                change = Span(old: change.old.dropFirst(), new: change.new.dropFirst())
            }

            if !change.isEmpty {
                result.append(change)
            }
        }

        return result
    }

    /// 一块里两侧相同的部分：块内对上的段，以及它们旁边逐字对上的 ASCII 标点，按顺序排列。
    ///
    /// 标点在两段对上的段之间的空当里比较：两侧之间都没有别的段时比较这一处空当；
    /// 两侧之间都有没对上的段时，前一段之后与后一段之前的空当各自比较；
    /// 只有一侧之间有段时，另一侧的这一处空当与它的两处空当连起来比较。
    ///
    /// - Parameters:
    ///   - block: 要比较的块。
    ///   - old: 组内旧版一侧。
    ///   - new: 组内新版一侧。
    ///   - pairs: 块内两侧对上的段，按升序排列。
    /// - Returns: 两侧长度相同、按顺序排列的各处相同部分。
    private static func equalParts(
        in block: Block,
        _ old: Side,
        _ new: Side,
        pairs: ArraySlice<(old: Int, new: Int)>
    ) -> [Span] {
        var result: [Span] = []

        // 两侧各自在前一段之后、后一段之前的空当，越过块内的段时取块的边界
        func gap(after previous: (old: Int, new: Int), before next: (old: Int, new: Int)) -> Span {
            let chunks = block.chunks
            let bounds = block.glyphs

            return Span(
                old: old.gap(after: previous.old, before: next.old, chunks: chunks.old, bounds: bounds.old),
                new: new.gap(after: previous.new, before: next.new, chunks: chunks.new, bounds: bounds.new)
            )
        }

        // 比较上一对段之后与这一对段之前的空当
        func compareGaps(_ forward: Span, _ backward: Span) {
            // 两侧之间都没有别的段，只有一处空当
            if forward == backward {
                result += punctuation([forward.old], [forward.new], old, new)
                return
            }

            // 两侧之间都有没对上的段，前后两处空当各自比较
            if forward.old != backward.old, forward.new != backward.new {
                result += punctuation([forward.old], [forward.new], old, new)
                result += punctuation([backward.old], [backward.new], old, new)
                return
            }

            // 只有一侧之间有段，另一侧的一处空当与它的两处空当连起来比较
            if forward.old == backward.old {
                result += punctuation([forward.old], [forward.new, backward.new], old, new)
            } else {
                result += punctuation([forward.old, backward.old], [forward.new], old, new)
            }
        }

        let first = (old: block.chunks.old.lowerBound, new: block.chunks.new.lowerBound)
        var forward = gap(after: (first.old - 1, first.new - 1), before: first)

        for pair in pairs {
            compareGaps(forward, gap(after: (pair.old - 1, pair.new - 1), before: pair))
            result.append(Span(old: old.chunks[pair.old].glyphs, new: new.chunks[pair.new].glyphs))
            forward = gap(after: pair, before: (pair.old + 1, pair.new + 1))
        }

        let end = (old: block.chunks.old.upperBound, new: block.chunks.new.upperBound)
        compareGaps(forward, gap(after: (end.old - 1, end.new - 1), before: end))

        return result
    }

    /// 按最长公共子序列逐字对上两侧几处空当里的 ASCII 标点；一侧有两处空当时连起来比较。
    ///
    /// - Parameters:
    ///   - oldGaps: 旧版一侧的空当，按顺序排列。
    ///   - newGaps: 新版一侧的空当，按顺序排列。
    ///   - old: 组内旧版一侧。
    ///   - new: 组内新版一侧。
    /// - Returns: 对上的标点，每处一个字。
    private static func punctuation(
        _ oldGaps: [Range<Int>],
        _ newGaps: [Range<Int>],
        _ old: Side,
        _ new: Side
    ) -> [Span] {
        let marks = (
            old: oldGaps.joined().filter { old.glyphs[$0].kind == .punctuation },
            new: newGaps.joined().filter { new.glyphs[$0].kind == .punctuation }
        )

        let pairs = matches(
            marks.old.map { old.glyphs[$0].character },
            marks.new.map { new.glyphs[$0].character }
        )

        return pairs.map { pair in
            let index1 = marks.old[pair.old]
            let index2 = marks.new[pair.new]

            return Span(old: index1 ..< index1 + 1, new: index2 ..< index2 + 1)
        }
    }
}

// MARK: DiffWordFragment.Side

extension DiffWordFragment {
    /// 修改组的一侧：组内各行依次排开的字，以及其中参与求最长公共子序列的段。
    private struct Side {
        /// 组内各行的字与行尾的换行。
        private(set) var glyphs: [Glyph] = []

        /// 词与换行，按顺序排列。
        private(set) var chunks: [Chunk] = []

        /// 把组内一侧的行依次排开；文件末尾没有换行的那一行后面跟着无换行提示，其余各行末尾都带上换行。
        ///
        /// - Parameter rows: 组内一侧的显示行，可以含无换行提示。
        init(_ rows: ArraySlice<DiffDisplayLine>) {
            let lines = rows.filter { !$0.isNotice }
            let endsWithNewline = rows.last?.isNotice != true

            for (index, line) in lines.enumerated() {
                append(line)

                if index < lines.count - 1 || endsWithNewline {
                    appendNewline(after: line)
                }
            }
        }

        /// 一段是否是所在行的第一段。
        ///
        /// - Parameter index: 段的序号。
        /// - Returns: 它是开头的第一段，或紧跟在换行之后。
        func isFirstInLine(_ index: Int) -> Bool {
            index == 0 || chunks[index - 1].isNewline
        }

        /// 切分点之后的第一个字。
        ///
        /// - Parameter index: 切分点所在的段，-1 是开头，段数是末尾，其余是一个换行。
        /// - Returns: 开头时是 0，末尾时是字数，其余是这个换行之后的位置。
        func offset(after index: Int) -> Int {
            if index < 0 {
                return 0
            }

            return index < chunks.count ? chunks[index].glyphs.upperBound : glyphs.count
        }

        /// 块内前一段之后、后一段之前的字。
        ///
        /// - Parameters:
        ///   - previous: 前一段的序号，在块内第一段之前时取块的开头。
        ///   - next: 后一段的序号，在块内最后一段之后时取块的末尾。
        ///   - chunks: 块内的段。
        ///   - bounds: 块内的字。
        /// - Returns: 两段之间的字，不含两端的段。
        func gap(
            after previous: Int,
            before next: Int,
            chunks range: Range<Int>,
            bounds: Range<Int>
        ) -> Range<Int> {
            let start = range.contains(previous) ? chunks[previous].glyphs.upperBound : bounds.lowerBound
            let end = range.contains(next) ? chunks[next].glyphs.lowerBound : bounds.upperBound

            return start ..< end
        }

        /// 把一行切成字，连续的词字合成一段，不用空格分词的文字与其它字符各自成段，空白与 ASCII 标点不成段。
        ///
        /// - Parameter line: 组内一侧的一个显示行，不是无换行提示。
        private mutating func append(_ line: DiffDisplayLine) {
            let source = line.source
            var offset = 0
            var word: (glyph: Int, start: String.Index)? = nil

            for index in source.indices {
                let character = source[index]
                let kind = TokenKind(character)

                // 词字以外的字结束正在延续的词
                if kind != .word, let current = word {
                    let text = source[current.start ..< index]
                    chunks.append(Chunk(text: text, glyphs: current.glyph ..< glyphs.count))
                    word = nil
                }

                switch kind {
                case .word where word == nil:
                    word = (glyphs.count, index)

                case .continuousScript, .other:
                    let text = source[index ..< source.index(after: index)]
                    chunks.append(Chunk(text: text, glyphs: glyphs.count ..< glyphs.count + 1))

                default:
                    break
                }

                let range = offset ..< offset + character.utf16.count
                glyphs.append(Glyph(character: character, kind: kind, line: line.lineID, range: range))
                offset = range.upperBound
            }

            if let current = word {
                chunks.append(Chunk(text: source[current.start...], glyphs: current.glyph ..< glyphs.count))
            }
        }

        /// 在一行末尾加上换行，换行单独成段。
        ///
        /// - Parameter line: 换行所在的显示行。
        private mutating func appendNewline(after line: DiffDisplayLine) {
            let end = line.source.utf16.count

            chunks.append(Chunk(text: "\n", glyphs: glyphs.count ..< glyphs.count + 1))
            glyphs.append(Glyph(character: "\n", kind: .newline, line: line.lineID, range: end ..< end))
        }
    }
}

// MARK: DiffWordFragment.Glyph

extension DiffWordFragment {
    /// 组内一侧的一个字：一个字素簇，或一行末尾的换行。
    private struct Glyph {
        /// 比较用的字，按 Unicode 标准等价判断相同；换行是 “\n”。
        let character: Character

        /// 字的类别。
        let kind: TokenKind

        /// 所属行的块内行序号。
        let line: Int

        /// 在所属行原文中的范围，偏移按 UTF-16 计；换行的范围为空。
        let range: Range<Int>

        /// 剪掉片段两端相同的字时，只剪空白与换行。
        var isSpace: Bool {
            kind == .whitespace || kind == .newline
        }
    }
}

// MARK: DiffWordFragment.Chunk

extension DiffWordFragment {
    /// 参与求最长公共子序列的一段：一个词，或一个换行。
    private struct Chunk {
        /// 比较用的文字，按 Unicode 标准等价判断相同；换行是 “\n”，词不含换行。
        let text: Substring

        /// 这一段的字在所属一侧的范围。
        let glyphs: Range<Int>

        /// 是否是换行。
        var isNewline: Bool {
            text == "\n"
        }
    }
}

// MARK: DiffWordFragment.Span

extension DiffWordFragment {
    /// 两侧各一段范围：一块在两侧的段或字，或一处相同、不同的部分在两侧的字。
    private struct Span: Equatable {
        /// 旧版一侧的范围。
        var old: Range<Int>

        /// 新版一侧的范围。
        var new: Range<Int>

        /// 两侧是否都为空。
        var isEmpty: Bool {
            old.isEmpty && new.isEmpty
        }

        /// 与紧接在后面的一段连成一段。
        ///
        /// - Parameter next: 两侧都从这一段的末尾或其后开始的一段。
        /// - Returns: 两侧都从这一段的开头延续到后一段的末尾。
        func joined(with next: Self) -> Self {
            Self(old: old.lowerBound ..< next.old.upperBound, new: new.lowerBound ..< next.new.upperBound)
        }
    }
}

// MARK: DiffWordFragment.Block

extension DiffWordFragment {
    /// 一组切出的一块，带着判断相邻两块能否合并的几项。
    private struct Block {
        /// 块内两侧的段。
        private(set) var chunks: Span

        /// 块内两侧的字。
        private(set) var glyphs: Span

        /// 块内有两侧对上的词，不只靠换行对上。
        private(set) var hasEqualWords: Bool

        /// 块内任一侧有词。
        private(set) var hasWordsInside: Bool

        /// 两侧去掉空白与换行后相同。
        private(set) var isEqualIgnoringWhitespace: Bool

        /// 切出两个切分点之间的一块，块含结束处的切分点。
        ///
        /// - Parameters:
        ///   - old: 组内旧版一侧。
        ///   - new: 组内新版一侧。
        ///   - start: 两侧开始处的切分点，-1 是开头，其余是一个换行。
        ///   - end: 两侧结束处的切分点，段数是末尾，其余是一个换行。
        ///   - hasEqualWords: 块内有没有两侧对上的词。
        init(
            _ old: Side,
            _ new: Side,
            from start: (old: Int, new: Int),
            to end: (old: Int, new: Int),
            hasEqualWords: Bool
        ) {
            chunks = Span(
                old: max(0, start.old + 1) ..< min(end.old + 1, old.chunks.count),
                new: max(0, start.new + 1) ..< min(end.new + 1, new.chunks.count)
            )

            glyphs = Span(
                old: old.offset(after: start.old) ..< old.offset(after: end.old),
                new: new.offset(after: start.new) ..< new.offset(after: end.new)
            )

            self.hasEqualWords = hasEqualWords

            hasWordsInside =
                old.chunks[chunks.old].contains { !$0.isNewline }
                    || new.chunks[chunks.new].contains { !$0.isNewline }

            // 去掉空白与换行后逐字比较
            let visible = (
                old: old.glyphs[glyphs.old].lazy.filter { !$0.isSpace }.map(\.character),
                new: new.glyphs[glyphs.new].lazy.filter { !$0.isSpace }.map(\.character)
            )

            isEqualIgnoringWhitespace = visible.old.elementsEqual(visible.new)
        }

        /// 按 JetBrains IDE 的规则判断能否与后一块合成一块。
        ///
        /// - Parameter next: 紧接在后面的一块。
        /// - Returns: 两块都只靠换行对上、都只差空白，或其中一块没有词时为 true。
        func merges(with next: Self) -> Bool {
            if !hasEqualWords, !next.hasEqualWords {
                return true
            }

            if isEqualIgnoringWhitespace, next.isEqualIgnoringWhitespace {
                return true
            }

            return !hasWordsInside || !next.hasWordsInside
        }

        /// 与后一块合成一块。
        ///
        /// - Parameter next: 紧接在后面的一块。
        /// - Returns: 覆盖两块的一块。
        func merged(with next: Self) -> Self {
            var result = self
            result.chunks = chunks.joined(with: next.chunks)
            result.glyphs = glyphs.joined(with: next.glyphs)
            result.hasEqualWords = hasEqualWords || next.hasEqualWords
            result.hasWordsInside = hasWordsInside || next.hasWordsInside
            result.isEqualIgnoringWhitespace = isEqualIgnoringWhitespace && next.isEqualIgnoringWhitespace

            return result
        }
    }
}

// MARK: DiffWordFragment.TokenKind

extension DiffWordFragment {
    /// 字的类别，按字素簇的第一个码位判断。
    private enum TokenKind {
        /// 字母、数字与下划线。
        case word

        /// 空格、制表符、回车等空白。
        case whitespace

        /// ASCII 标点，`_` 除外；不成段，只在对上的词旁边逐字比较。
        case punctuation

        /// 词与词之间不用空格隔开的文字，每个字单独成段。
        ///
        /// 分法取 JetBrains IDE 的逐词比较：汉字、假名、泰文、爪哇文与基本多文种平面以外的字母；
        /// 谚文按空格分词，与拉丁字母一样连成词。
        case continuousScript

        /// ASCII 以外的标点、符号与 emoji 等其它字符，每个字单独成段。
        case other

        /// 行尾的换行，由组内的行连起来时加上，不出现在一行之内。
        case newline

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

            // ASCII 里除字母、数字、下划线、空白与控制字符以外的都是标点
            if character.isASCII, character != "_", character.isPunctuation || character.isSymbol {
                self = .punctuation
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
