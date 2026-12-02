import Foundation

// MARK: - UTF16Range

/// 与平台无关的 UTF-16 偏移范围，用于跨边界传递纯值文本映射。
public struct UTF16Range: Sendable, Equatable, Hashable, Codable {
    /// 起始偏移（UTF-16 码元索引）。
    public var location: Int

    /// 长度（UTF-16 码元数）。
    public var length: Int

    /// 结束位置（不含）。
    public var upperBound: Int { location + length }

    /// 创建 UTF-16 范围。
    ///
    /// - Parameters:
    ///   - location: 起始偏移。
    ///   - length: 码元长度。
    public init(location: Int, length: Int) {
        self.location = location
        self.length = length
    }
}

// MARK: - TextSourceMap

/// 合并连续的一对一字符映射，制表符展开和隐藏的回车单独记录；复制只读取原文，不反向替换可见标记。
public struct TextSourceMap: Sendable, Equatable {
    /// 一段显示范围与它对应的原文范围。
    public struct Segment: Sendable, Equatable {
        /// 显示串内的 UTF-16 范围，隐藏字符的长度为零。
        public var display: UTF16Range

        /// 原文内的 UTF-16 范围。
        public var source: UTF16Range

        /// 创建单个映射片段。
        public init(display: UTF16Range, source: UTF16Range) {
            self.display = display
            self.source = source
        }
    }

    /// 已按原文顺序排好的片段。
    public private(set) var segments: [Segment] = []

    /// 原文的累计 UTF-16 长度。
    public private(set) var sourceLength = 0

    /// 显示串的累计 UTF-16 长度。
    public private(set) var displayLength = 0

    /// 创建空的映射表。
    public init() { }

    /// 记录一个字符的显示长度；普通连续字符合并，避免长文件逐字符保存对象。
    public mutating func append(source: Int, display: Int) {
        if
            source == display,
            let last = segments.last,
            last.source.length == last.display.length
        {
            segments[segments.count - 1].source.length += source
            segments[segments.count - 1].display.length += display
        } else {
            segments.append(Segment(
                display: UTF16Range(location: displayLength, length: display),
                source: UTF16Range(location: sourceLength, length: source)
            ))
        }

        sourceLength += source
        displayLength += display
    }

    /// 追加另一行的映射，保持各段的源与显示长度关系。
    public mutating func append(_ mapping: Self) {
        for segment in mapping.segments {
            append(source: segment.source.length, display: segment.display.length)
        }
    }

    /// 将非空的显示选区还原为源范围；选中部分 Tab 也只复制一个原始 Tab。
    ///
    /// - Parameter range: 显示文本内的 UTF-16 选区范围。
    public func sourceRange(for range: UTF16Range) -> UTF16Range {
        guard range.length > 0 else {
            return UTF16Range(location: 0, length: 0)
        }

        let lower = max(0, range.location)
        let upper = min(displayLength, range.upperBound)
        var start: Int?
        var end = 0

        for segment in segments {
            let left = segment.display.location
            let right = segment.display.upperBound
            let hidden = segment.display.length == 0

            guard hidden ? (left >= lower && left <= upper) : (right > lower && left < upper) else {
                continue
            }

            let identity = segment.source.length == segment.display.length
            let sourceStart = segment.source.location + (identity ? max(0, lower - left) : 0)
            let sourceEnd = segment.source.upperBound - (identity ? max(0, right - upper) : 0)
            start = min(start ?? sourceStart, sourceStart)
            end = max(end, sourceEnd)
        }

        return UTF16Range(location: start ?? 0, length: end - (start ?? 0))
    }
}
