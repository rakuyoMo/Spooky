import Foundation
import SpookyCoreBindings

// MARK: - BlameCommit

/// Blame 结果中引入某些行的提交，只包含 `--porcelain` 给出的元信息。
public struct BlameCommit: Sendable, Equatable, Identifiable {
    /// 完整对象标识，不限定 SHA-1 的长度。
    public let id: String

    /// 作者姓名。
    public let author: String

    /// 作者邮箱，不含尖括号。
    public let authorEmail: String

    /// 作者日期。
    public let authorDate: Date

    /// 提交人姓名。
    public let committer: String

    /// 提交人邮箱，不含尖括号。
    public let committerEmail: String

    /// 提交人日期。
    public let commitDate: Date

    /// 提交标题。
    public let summary: String

    /// 短哈希只用于显示，动作始终使用完整对象标识。
    public var shortID: String { String(id.prefix(8)) }
}

// MARK: - BlameGroup

/// 连续来自同一提交的一段行；Git 按原文件中连续的行分段，相邻两段可以属于同一提交。
public struct BlameGroup: Sendable, Equatable {
    /// 引入这些行的提交。
    public let commitID: String

    /// 本段第一行在当前版本中的行号，从 1 开始。
    public let firstLine: Int

    /// 本段的行数。
    public let lineCount: Int

    /// 本段第一行在引入它的提交中的行号。
    public let originalLine: Int

    /// 创建逐行追溯分段。
    package init(commitID: String, firstLine: Int, lineCount: Int, originalLine: Int) {
        self.commitID = commitID
        self.firstLine = firstLine
        self.lineCount = lineCount
        self.originalLine = originalLine
    }
}

// MARK: - FileBlame

/// 一个版本的逐行追溯结果：按段排列的提交归属与各行原文。
public struct FileBlame: Sendable, Equatable {
    /// 结果中出现的提交，按完整哈希索引。
    public let commits: [String: BlameCommit]

    /// 覆盖全部行、按行号排列的段。
    public let groups: [BlameGroup]

    /// 各行原文，不含行尾换行。
    public let lines: [String]

    /// 转换为 Rust FFI 逐行追溯紧凑结构。
    package var ffiValue: FfiFileBlame {
        let ffiCommits = commits.values
            .sorted { $0.id < $1.id }
            .map { commit in
                FfiBlameCommit(
                    id: commit.id,
                    author: commit.author,
                    authorEmail: commit.authorEmail,
                    authorTimestamp: Int64(commit.authorDate.timeIntervalSince1970),
                    committer: commit.committer,
                    committerEmail: commit.committerEmail,
                    commitTimestamp: Int64(commit.commitDate.timeIntervalSince1970),
                    summary: commit.summary
                )
            }

        let ffiGroups = groups.map { group in
            FfiBlameGroup(
                // swiftformat:disable:next acronyms
                commitId: group.commitID,
                firstLine: UInt32(max(0, group.firstLine)),
                lineCount: UInt32(max(0, group.lineCount)),
                originalLine: UInt32(max(0, group.originalLine))
            )
        }

        let packed = FileRevisionContent.encodeLines(lines)

        return FfiFileBlame(
            commits: ffiCommits,
            groups: ffiGroups,
            linesBytes: packed.bytes,
            lineLengths: packed.lineLengths
        )
    }

    /// 创建逐行追溯结果。
    package init(commits: [String: BlameCommit], groups: [BlameGroup], lines: [String]) {
        self.commits = commits
        self.groups = groups
        self.lines = lines
    }

    /// 从 Rust FFI 紧凑缓冲区结构解包各提交、分段与逐行文本。
    package init(ffi: FfiFileBlame) {
        let commitEntries = ffi.commits.map { commit in
            let converted = BlameCommit(
                id: commit.id,
                author: commit.author,
                authorEmail: commit.authorEmail,
                authorDate: Date(timeIntervalSince1970: Double(commit.authorTimestamp)),
                committer: commit.committer,
                committerEmail: commit.committerEmail,
                commitDate: Date(timeIntervalSince1970: Double(commit.commitTimestamp)),
                summary: commit.summary
            )

            return (commit.id, converted)
        }

        let groups = ffi.groups.map {
            BlameGroup(
                // swiftformat:disable:next acronyms
                commitID: $0.commitId,
                firstLine: Int($0.firstLine),
                lineCount: Int($0.lineCount),
                originalLine: Int($0.originalLine)
            )
        }

        // 单遍按 `lineLengths` 从紧凑拼接缓冲区切分出逐行原文。
        let lines: [String] = ffi.linesBytes.withUnsafeBytes { buffer in
            guard let base = buffer.baseAddress else {
                return ffi.lineLengths.map { _ in "" }
            }

            var decoded: [String] = []
            decoded.reserveCapacity(ffi.lineLengths.count)
            var cursor = 0

            for rawLength in ffi.lineLengths {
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

        self.init(
            commits: Dictionary(uniqueKeysWithValues: commitEntries),
            groups: groups,
            lines: lines
        )
    }

    /// 经 Rust 核心解析 `blame --porcelain` 输出并解包为领域模型。
    package static func parse(_ data: Data) throws -> Self {
        let ffi: FfiFileBlame

        do {
            ffi = try fileViewsParseBlame(data: data)
        } catch {
            throw RepositoryReadError.fromFfiHistoryError(error)
        }

        return Self(ffi: ffi)
    }
}
