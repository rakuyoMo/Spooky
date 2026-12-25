import Foundation
import SpookyCoreBindings

// MARK: - ReflogCategory

/// 引用日志动作标记的三类配色：合并类、移动类与提交类。
public enum ReflogCategory: Sendable {
    /// 合并、拉取与变基。
    case merge

    /// 检出、重置与分支操作等只移动引用的动作。
    case move

    /// 提交、摘取与反转等生成新提交的动作。
    case commit
}

// MARK: - ReflogEntry

/// 引用日志里的一条记录：引用在某一时刻移到的提交，以及这次移动的说明。
public struct ReflogEntry: Sendable, Equatable, Identifiable {
    /// 平面索引记录表中每条引用日志描述符的固定字节步长。
    package static let recordStride = 104

    /// 记录在本次查询结果中的位置，从 0 起；同一提交可以出现多次，靠位置区分。
    public let id: Int

    /// 记录写入的时间。
    public let date: Date

    /// 引用日志的说明，如 `checkout: moving from main to feature`。
    public let message: String

    /// 这次移动后引用指向的提交。
    public let commit: HistoryCommit

    /// 说明里的命令名：第一个词去掉结尾的冒号，如 `commit`、`checkout`、`reset`。
    public var command: String {
        let word = message.prefix { $0 != " " }
        return String(word.hasSuffix(":") ? word.dropLast() : word)
    }

    /// 动作标记的配色类别，由命令名决定。
    public var category: ReflogCategory {
        switch command {
        case "merge", "pull", "rebase": .merge
        case "commit", "cherry-pick", "revert", "am": .commit
        default: .move
        }
    }

    /// 经 Rust 核心单遍扫描并验证引用日志输出，再由 104 字节定长描述符表直接切分构造记录数组。
    package static func parse(_ data: Data, offset: Int = 0) throws -> [Self] {
        guard offset >= 0 else {
            throw RepositoryReadError.invalidQuery
        }

        let records: Data

        do {
            records = try historyParseReflogRecords(data: data, offset: UInt64(offset))
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }

        return decode(from: data, records: records)
    }

    /// 单遍读取 104 字节小端序描述符表并从 `rawBytes` 切片构造引用日志条目。
    package static func decode(from rawBytes: Data, records: Data) -> [Self] {
        guard !records.isEmpty, records.count.isMultiple(of: Self.recordStride) else {
            return []
        }

        let count = records.count / Self.recordStride

        return rawBytes.withUnsafeBytes { rawBuffer in
            records.withUnsafeBytes { recordBuffer in
                guard let recordBase = recordBuffer.baseAddress else {
                    return []
                }

                var entries: [Self] = []
                entries.reserveCapacity(count)

                for index in 0 ..< count {
                    let recordPointer = recordBase + index * Self.recordStride
                    entries.append(
                        decodeSingle(
                            from: rawBuffer.baseAddress,
                            rawCount: rawBuffer.count,
                            recordPointer: recordPointer
                        )
                    )
                }

                return entries
            }
        }
    }

    /// 从指向单条 104 字节引用日志描述符的指针切分出 `ReflogEntry`。
    private static func decodeSingle(
        from rawBase: UnsafeRawPointer?,
        rawCount: Int,
        recordPointer: UnsafeRawPointer
    ) -> Self {
        // 前 80 字节为提交描述符，随后 24 字节依次为 id、时间戳与说明切片。
        let commit = HistoryCommit.decodeSingle(
            from: rawBase,
            rawCount: rawCount,
            recordPointer: recordPointer
        )
        let entryID = Int(
            UInt64(littleEndian: recordPointer.loadUnaligned(fromByteOffset: 80, as: UInt64.self))
        )
        let timestamp = Int64(
            littleEndian: recordPointer.loadUnaligned(fromByteOffset: 88, as: Int64.self)
        )
        let message = HistoryCommit.sliceString(
            recordPointer: recordPointer,
            spanOffset: 96,
            rawBase: rawBase,
            rawCount: rawCount
        )

        return Self(
            id: entryID,
            date: Date(timeIntervalSince1970: Double(timestamp)),
            message: message,
            commit: commit
        )
    }
}

// MARK: - ReflogPage

/// 一页引用日志与继续加载标记，额外读取一条即可判断是否还有下一页。
public struct ReflogPage: Sendable {
    /// 当前页的记录，从新到旧。
    public let entries: [ReflogEntry]

    /// 下一页是否仍有记录。
    public let hasMore: Bool

    /// 创建一页引用日志。
    package init(entries: [ReflogEntry], hasMore: Bool) {
        self.entries = entries
        self.hasMore = hasMore
    }
}
