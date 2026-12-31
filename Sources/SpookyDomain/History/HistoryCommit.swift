import Foundation
import SpookyCoreBindings

// MARK: - RepositoryReadError

/// 结构化 Git 输出损坏时拒绝显示不完整或错位的数据。
public enum RepositoryReadError: Error, Sendable, Equatable {
    /// 发生格式错误的查询名称。
    case malformedOutput(String)

    /// 查询参数不能表示单个提交或有界分页。
    case invalidQuery

    /// 将同步历史解析抛出的 FFI 错误映射为领域读取错误；其它错误原样透传。
    package static func fromFfiHistoryError(_ error: any Error) -> any Error {
        guard let ffiError = error as? FfiHistoryError else {
            return error
        }

        switch ffiError {
        case .InvalidQuery:
            return Self.invalidQuery

        case .MalformedOutput(let context):
            return Self.malformedOutput(context)

        case .MalformedDiff, .Git, .Ssh:
            return error
        }
    }
}

// MARK: - HistoryCommit

/// 历史中的不可变提交元信息，日期以 64 位 Unix 秒读取。
public struct HistoryCommit: Sendable, Equatable, Identifiable {
    /// 与 ``parse(_:)`` 配套的 log 格式：十个以 NUL 分隔的字段，正文在最后。
    package static let format = "--format=tformat:%H%x00%T%x00%P%x00%an%x00%ae%x00%at%x00%cn%x00%ce%x00%ct%x00%B"

    /// 平面索引记录表中每条提交描述符的固定字节步长。
    package static let recordStride = 80

    /// 完整对象标识，不限定 SHA-1 的长度。
    public let id: String

    /// 提交对应的树对象。
    public let tree: String

    /// 按 Git 原始顺序排列的父提交。
    public let parents: [String]

    /// 原始作者姓名。
    public let author: String

    /// 原始作者邮箱。
    public let authorEmail: String

    /// 作者日期。
    public let authorDate: Date

    /// 实际提交人姓名。
    public let committer: String

    /// 实际提交人邮箱。
    public let committerEmail: String

    /// 列表使用提交人日期。
    public let commitDate: Date

    /// 包含标题和正文的完整提交信息。
    public let message: String

    /// 列表只展示第一行，详情保留全文。
    public var subject: String { String(message.prefix { $0 != "\n" }) }

    /// 标题之外的提交正文；没有正文或只有空白时为 nil。
    public var body: String? {
        let lines = message.split(omittingEmptySubsequences: false, whereSeparator: \.isNewline)

        guard lines.count > 1 else {
            return nil
        }

        let body = lines.dropFirst()
        let content = body.drop(while: { $0.allSatisfy(\.isWhitespace) })
            .reversed()
            .drop(while: { $0.allSatisfy(\.isWhitespace) })
            .reversed()

        guard !content.isEmpty else {
            return nil
        }

        return content.joined(separator: "\n")
    }

    /// 短哈希只用于显示，动作始终使用完整对象标识。
    public var shortID: String { String(id.prefix(8)) }

    /// 构造具有完整作者、提交者与对象标识的提交快照。
    package init(
        id: String,
        tree: String,
        parents: [String],
        author: String,
        authorEmail: String,
        authorDate: Date,
        committer: String,
        committerEmail: String,
        commitDate: Date,
        message: String
    ) {
        self.id = id
        self.tree = tree
        self.parents = parents
        self.author = author
        self.authorEmail = authorEmail
        self.authorDate = authorDate
        self.committer = committer
        self.committerEmail = committerEmail
        self.commitDate = commitDate
        self.message = message
    }

    /// 经 Rust 核心单遍扫描并验证字段边界，再由定长描述符表直接切分原始字节构造提交列表。
    package static func parse(_ data: Data) throws -> [Self] {
        let records: Data

        do {
            records = try historyParseCommitsRecords(data: data)
        } catch {
            throw RepositoryReadError.fromFfiHistoryError(error)
        }

        return decode(from: data, records: records)
    }

    /// 单遍读取 80 字节小端序描述符表并从 `rawBytes` 切片构造提交数组。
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

                var commits: [Self] = []
                commits.reserveCapacity(count)

                var identityCache = IdentityStringCache()

                for index in 0 ..< count {
                    let recordPointer = recordBase + index * Self.recordStride
                    commits.append(
                        decodeSingle(
                            from: rawBuffer.baseAddress,
                            rawCount: rawBuffer.count,
                            recordPointer: recordPointer,
                            identityCache: &identityCache
                        )
                    )
                }

                return commits
            }
        }
    }

    /// 从指向单条 80 字节提交描述符的指针切分出 `HistoryCommit`，供提交列表与引用日志复用。
    package static func decodeSingle(
        from rawBase: UnsafeRawPointer?,
        rawCount: Int,
        recordPointer: UnsafeRawPointer
    ) -> Self {
        let authorTimestamp = Int64(
            littleEndian: recordPointer.loadUnaligned(fromByteOffset: 40, as: Int64.self)
        )
        let commitTimestamp = Int64(
            littleEndian: recordPointer.loadUnaligned(fromByteOffset: 64, as: Int64.self)
        )

        return Self(
            id: sliceString(recordPointer: recordPointer, spanOffset: 0, rawBase: rawBase, rawCount: rawCount),
            tree: sliceString(recordPointer: recordPointer, spanOffset: 8, rawBase: rawBase, rawCount: rawCount),
            parents: decodeParents(recordPointer: recordPointer, rawBase: rawBase, rawCount: rawCount),
            author: sliceString(recordPointer: recordPointer, spanOffset: 24, rawBase: rawBase, rawCount: rawCount),
            authorEmail: sliceString(recordPointer: recordPointer, spanOffset: 32, rawBase: rawBase, rawCount: rawCount),
            authorDate: Date(timeIntervalSince1970: Double(authorTimestamp)),
            committer: sliceString(recordPointer: recordPointer, spanOffset: 48, rawBase: rawBase, rawCount: rawCount),
            committerEmail: sliceString(recordPointer: recordPointer, spanOffset: 56, rawBase: rawBase, rawCount: rawCount),
            commitDate: Date(timeIntervalSince1970: Double(commitTimestamp)),
            message: sliceString(recordPointer: recordPointer, spanOffset: 72, rawBase: rawBase, rawCount: rawCount)
        )
    }

    /// 按小端序 `(offset, len)` 描述符从原始字节缓冲区安全解码 UTF-8 字符串。
    package static func sliceString(
        recordPointer: UnsafeRawPointer,
        spanOffset: Int,
        rawBase: UnsafeRawPointer?,
        rawCount: Int
    ) -> String {
        let start = Int(
            UInt32(littleEndian: recordPointer.loadUnaligned(fromByteOffset: spanOffset, as: UInt32.self))
        )
        let length = Int(
            UInt32(littleEndian: recordPointer.loadUnaligned(fromByteOffset: spanOffset + 4, as: UInt32.self))
        )

        guard length > 0, let rawBase, start + length <= rawCount else {
            return ""
        }

        let slice = UnsafeRawBufferPointer(start: rawBase + start, count: length)
        return String(decoding: slice, as: UTF8.self)
    }

    /// 解码父提交列表：空切片返回空数组，单父提交不含空格时直接构造单元素数组。
    private static func decodeParents(
        recordPointer: UnsafeRawPointer,
        rawBase: UnsafeRawPointer?,
        rawCount: Int
    ) -> [String] {
        let start = Int(
            UInt32(littleEndian: recordPointer.loadUnaligned(fromByteOffset: 16, as: UInt32.self))
        )
        let length = Int(
            UInt32(littleEndian: recordPointer.loadUnaligned(fromByteOffset: 20, as: UInt32.self))
        )

        guard length > 0, let rawBase, start + length <= rawCount else {
            return []
        }

        let slice = UnsafeRawBufferPointer(start: rawBase + start, count: length)

        // 单父提交没有空格字节，借助 memchr 快速判定并直接构造字符串。
        guard memchr(rawBase + start, 32, length) != nil else {
            return [String(decoding: slice, as: UTF8.self)]
        }

        return slice.split(separator: 32, omittingEmptySubsequences: true).map {
            String(decoding: $0, as: UTF8.self)
        }
    }
}

extension HistoryCommit {
    /// 按 ``format`` 的字段顺序解出一个提交；引用日志在同一条记录前面另加字段时也用它。
    ///
    /// - Parameter fields: 恰好十个字段，正文在最后。
    package init(fields values: [String]) throws {
        guard values.count == 10 else { throw RepositoryReadError.malformedOutput("log") }

        let parents: [String] =
            if values[2].isEmpty {
                []

            } else if values[2].utf8.contains(32) {
                values[2].split(separator: " ").map(String.init)

            } else {
                // 单父提交直接复用字段字符串，避免拆分后再复制哈希。
                [values[2]]
            }

        guard
            GitObjectID.isValid(values[0]), GitObjectID.isValid(values[1]),
            parents.allSatisfy(GitObjectID.isValid),
            let authorTime = Int64(values[5]), let commitTime = Int64(values[8])
        else { throw RepositoryReadError.malformedOutput("log") }

        self.init(
            id: values[0],
            tree: values[1],
            parents: parents,
            author: values[3],
            authorEmail: values[4],
            authorDate: Date(timeIntervalSince1970: Double(authorTime)),
            committer: values[6],
            committerEmail: values[7],
            commitDate: Date(timeIntervalSince1970: Double(commitTime)),
            message: values[9]
        )
    }

    /// 结合页内单槽身份缓存从 80 字节提交描述符解码单条提交，供分页批量解码热路径使用。
    fileprivate static func decodeSingle(
        from rawBase: UnsafeRawPointer?,
        rawCount: Int,
        recordPointer: UnsafeRawPointer,
        identityCache: inout IdentityStringCache
    ) -> Self {
        let authorTimestamp = Int64(
            littleEndian: recordPointer.loadUnaligned(fromByteOffset: 40, as: Int64.self)
        )
        let commitTimestamp = Int64(
            littleEndian: recordPointer.loadUnaligned(fromByteOffset: 64, as: Int64.self)
        )
        let identities = identityCache.decodeIdentities(
            recordPointer: recordPointer,
            rawBase: rawBase,
            rawCount: rawCount
        )

        return Self(
            id: sliceString(recordPointer: recordPointer, spanOffset: 0, rawBase: rawBase, rawCount: rawCount),
            tree: sliceString(recordPointer: recordPointer, spanOffset: 8, rawBase: rawBase, rawCount: rawCount),
            parents: decodeParents(recordPointer: recordPointer, rawBase: rawBase, rawCount: rawCount),
            author: identities.author,
            authorEmail: identities.authorEmail,
            authorDate: Date(timeIntervalSince1970: Double(authorTimestamp)),
            committer: identities.committer,
            committerEmail: identities.committerEmail,
            commitDate: Date(timeIntervalSince1970: Double(commitTimestamp)),
            message: sliceString(recordPointer: recordPointer, spanOffset: 72, rawBase: rawBase, rawCount: rawCount)
        )
    }
}

// MARK: - IdentityStringCache

/// 页内相邻提交的身份字符串单槽复用器。
///
/// 在单页 `decode(from:records:)` 循环期间，`rawBytes` 缓冲区地址固定不变；
/// 通过比对原始字节偏移与 `memcmp` 复用相同作者或提交人字符串，避免重复 UTF-8 校验与堆分配。
private struct IdentityStringCache {
    /// 单条身份字段的页内复用槽位，保存上一次在原始字节缓冲中的位置与已构造字符串。
    private struct Slot {
        /// 上次命中的原始字节起始偏移。
        var start = 0

        /// 上次命中的原始字节长度。
        var length = 0

        /// 对应的已解码字符串。
        var value = ""

        /// 判断候选字节切片是否与本槽位完全相等。
        func matches(
            start candidateStart: Int,
            length candidateLength: Int,
            rawBase: UnsafeRawPointer
        ) -> Bool {
            length == candidateLength
                && length > 0
                && memcmp(rawBase + start, rawBase + candidateStart, length) == 0
        }
    }

    /// 上一条提交的作者姓名槽位。
    private var lastAuthor = Slot()

    /// 上一条提交的作者邮箱槽位。
    private var lastAuthorEmail = Slot()

    /// 上一条提交的提交人姓名槽位。
    private var lastCommitter = Slot()

    /// 上一条提交的提交人邮箱槽位。
    private var lastCommitterEmail = Slot()

    /// 解码本条提交的作者姓名、作者邮箱、提交人姓名与提交人邮箱。
    mutating func decodeIdentities(
        recordPointer: UnsafeRawPointer,
        rawBase: UnsafeRawPointer?,
        rawCount: Int
    ) -> (author: String, authorEmail: String, committer: String, committerEmail: String) {
        let authorSpan = readSpan(recordPointer: recordPointer, spanOffset: 24, rawCount: rawCount)
        let author = decodeCached(span: authorSpan, rawBase: rawBase, slot: &lastAuthor)

        let authorEmailSpan = readSpan(recordPointer: recordPointer, spanOffset: 32, rawCount: rawCount)
        let authorEmail = decodeCached(span: authorEmailSpan, rawBase: rawBase, slot: &lastAuthorEmail)

        let committerSpan = readSpan(recordPointer: recordPointer, spanOffset: 48, rawCount: rawCount)
        let committer = decodeCommitterField(
            span: committerSpan,
            authorSpan: authorSpan,
            authorValue: author,
            rawBase: rawBase,
            slot: &lastCommitter
        )

        let committerEmailSpan = readSpan(recordPointer: recordPointer, spanOffset: 56, rawCount: rawCount)
        let committerEmail = decodeCommitterField(
            span: committerEmailSpan,
            authorSpan: authorEmailSpan,
            authorValue: authorEmail,
            rawBase: rawBase,
            slot: &lastCommitterEmail
        )

        return (author, authorEmail, committer, committerEmail)
    }

    /// 读取并校验小端序 `(offset, len)` 切片范围；越界或空切片返回长度 `0`。
    private func readSpan(
        recordPointer: UnsafeRawPointer,
        spanOffset: Int,
        rawCount: Int
    ) -> (start: Int, length: Int) {
        let start = Int(
            UInt32(littleEndian: recordPointer.loadUnaligned(fromByteOffset: spanOffset, as: UInt32.self))
        )
        let length = Int(
            UInt32(littleEndian: recordPointer.loadUnaligned(fromByteOffset: spanOffset + 4, as: UInt32.self))
        )

        guard length > 0, start + length <= rawCount else {
            return (0, 0)
        }

        return (start, length)
    }

    /// 按单槽缓存解码字段：命中上一条字节切片时直接复用，否则按 UTF-8 解码并刷新槽位。
    private func decodeCached(
        span: (start: Int, length: Int),
        rawBase: UnsafeRawPointer?,
        slot: inout Slot
    ) -> String {
        guard span.length > 0, let rawBase else {
            return ""
        }

        if slot.matches(start: span.start, length: span.length, rawBase: rawBase) {
            return slot.value
        }

        let slice = UnsafeRawBufferPointer(start: rawBase + span.start, count: span.length)
        let decoded = String(decoding: slice, as: UTF8.self)

        slot = Slot(start: span.start, length: span.length, value: decoded)
        return decoded
    }

    /// 解码提交人字段：优先与本条作者字段比对，再尝试复用上一条提交人缓存，最后回退按 UTF-8 解码。
    private func decodeCommitterField(
        span: (start: Int, length: Int),
        authorSpan: (start: Int, length: Int),
        authorValue: String,
        rawBase: UnsafeRawPointer?,
        slot: inout Slot
    ) -> String {
        guard span.length > 0, let rawBase else {
            return ""
        }

        let matchesAuthor = span.length == authorSpan.length
            && memcmp(rawBase + span.start, rawBase + authorSpan.start, span.length) == 0

        // 本条提交人字节与作者完全一致时直接复用，省去 UTF-8 校验与堆分配。
        if matchesAuthor {
            slot = Slot(start: span.start, length: span.length, value: authorValue)
            return authorValue
        }

        return decodeCached(span: span, rawBase: rawBase, slot: &slot)
    }
}

// MARK: - HistoryPage

/// 一页历史与继续加载标记，额外读取一条即可判断是否存在下一页。
public struct HistoryPage: Sendable {
    /// 当前页的提交。
    public let commits: [HistoryCommit]

    /// 下一页是否仍有数据。
    public let hasMore: Bool

    /// 组合读取出的原始字段，供调用方发布快照。
    package init(commits: [HistoryCommit], hasMore: Bool) {
        self.commits = commits
        self.hasMore = hasMore
    }

    /// 从 `offset` 起连着读出 `limit` 个提交：分页一次最多读 1000 个，超出时接着往下读，读满或没有下一页为止。
    ///
    /// - Parameters:
    ///   - offset: 第一个提交的位置。
    ///   - limit: 要读的提交数。
    ///   - read: 读取一页，参数是这一页的位置与条数。
    /// - Returns: 读到的提交连成的一页。
    public static func reading(
        from offset: Int = 0,
        limit: Int,
        _ read: @Sendable (_ offset: Int, _ limit: Int) async throws -> Self
    ) async throws -> Self {
        var commits: [HistoryCommit] = []
        var hasMore = true

        while hasMore, commits.count < limit {
            let page = try await read(offset + commits.count, min(limit - commits.count, 1000))

            commits += page.commits
            hasMore = page.hasMore
        }

        return Self(commits: commits, hasMore: hasMore)
    }
}

// MARK: - CommitFileChange

/// 提交变更集中的单个文件，路径来自 NUL 字段而非补丁标题。
public struct CommitFileChange: Sendable, Equatable, Identifiable {
    /// 修改后的路径，删除时为原路径。
    public let path: String

    /// 重命名或复制的来源路径。
    public let originalPath: String?

    /// Git raw 格式中的状态字母，包含类型变化。
    public let status: String

    /// 文本新增行数，二进制为 nil。
    public var additions: Int?

    /// 文本删除行数，二进制为 nil。
    public var deletions: Int?

    /// 新路径作为变更集内的稳定标识。
    public var id: String { path }

    /// 转换为 Rust FFI 文件变更记录。
    package var ffiValue: FfiCommitFileChange {
        FfiCommitFileChange(
            path: path,
            originalPath: originalPath,
            status: status,
            additions: additions.flatMap { UInt64(exactly: $0) },
            deletions: deletions.flatMap { UInt64(exactly: $0) }
        )
    }

    /// 组合读取出的原始字段，供调用方发布快照。
    package init(path: String, originalPath: String?, status: String, additions: Int?, deletions: Int?) {
        self.path = path
        self.originalPath = originalPath
        self.status = status
        self.additions = additions
        self.deletions = deletions
    }

    /// 从 Rust FFI 文件变更记录构造领域模型。
    package init(ffi: FfiCommitFileChange) {
        self.init(
            path: ffi.path,
            originalPath: ffi.originalPath,
            status: ffi.status,
            additions: ffi.additions.map(Int.init),
            deletions: ffi.deletions.map(Int.init)
        )
    }

    /// 经 Rust 核心解析 `--raw --numstat -z` 输出，保留二进制与重命名的准确统计配对。
    ///
    /// - Parameter combined: 请求的是组合 Diff。合并提交的记录以 `::` 开头、没有增删行数；
    ///   同一输出里的 numstat 是与第一父提交比较的结果，对不上单父记录的统计忽略。
    package static func parse(_ data: Data, combined: Bool = false) throws -> [Self] {
        do {
            return try historyParseCommitFileChanges(data: data, combined: combined).map(Self.init(ffi:))
        } catch {
            throw RepositoryReadError.fromFfiHistoryError(error)
        }
    }
}

// MARK: - CommitDiff

/// 历史补丁只读，沿用工作区的大 Diff 阈值与解析器。
public struct CommitDiff: Sendable, Equatable {
    /// 单次补丁字节数。
    public let byteCount: Int

    /// 超过阈值时等待用户放行。
    public let diff: RepositoryDiff?

    /// 忽略空白后没有剩下任何改动；变更集列出的文件一定有差异，空补丁只能来自空白。
    public let onlyWhitespaceChanges: Bool

    /// 补丁内容的 O(1) SHA-256 摘要，供只读 Diff 视图缓存键比较与哈希复用。
    public let contentDigest: Data

    /// 组合读取出的原始字段，供调用方发布快照。
    package init(
        byteCount: Int,
        diff: RepositoryDiff?,
        onlyWhitespaceChanges: Bool,
        contentDigest: Data? = nil
    ) {
        self.byteCount = byteCount
        self.diff = diff
        self.onlyWhitespaceChanges = onlyWhitespaceChanges
        self.contentDigest = contentDigest ?? Self.digest(
            byteCount: byteCount,
            diff: diff,
            onlyWhitespaceChanges: onlyWhitespaceChanges
        )
    }

    /// 从 Rust FFI 提交补丁与平面解析缓冲区构造领域模型，并对原始补丁字节一次性计算 SHA-256 摘要。
    package init(ffi: FfiCommitDiff) {
        let byteCount = Int(ffi.byteCount)
        let digest = Self.digest(
            byteCount: byteCount,
            onlyWhitespaceChanges: ffi.onlyWhitespaceChanges,
            hasDiff: ffi.parsedDiff != nil,
            patch: ffi.patch
        )

        self.init(
            byteCount: byteCount,
            diff: ffi.parsedDiff.map { RepositoryDiff(patch: ffi.patch, parsed: $0) },
            onlyWhitespaceChanges: ffi.onlyWhitespaceChanges,
            contentDigest: digest
        )
    }
}

extension CommitDiff {
    /// 基于原始补丁字节与状态标记计算稳定 SHA-256 摘要。
    private static func digest(
        byteCount: Int,
        onlyWhitespaceChanges: Bool,
        hasDiff: Bool,
        patch: Data
    ) -> Data {
        let flags = Data([(onlyWhitespaceChanges ? 1 : 0) | (hasDiff ? 2 : 0)])

        return foundationSha256Chunks(chunks: [
            Data("commit-diff-patch-v1\0".utf8),
            littleEndianBytes(byteCount),
            flags,
            patch,
        ])
    }

    /// 基于已解析的文件头与差异块原文字节计算稳定 SHA-256 摘要。
    private static func digest(
        byteCount: Int,
        diff: RepositoryDiff?,
        onlyWhitespaceChanges: Bool
    ) -> Data {
        let flags = Data([(onlyWhitespaceChanges ? 1 : 0) | (diff != nil ? 2 : 0)])
        let nul = Data([0])

        var chunks: [Data] = [
            Data("commit-diff-model-v1\0".utf8),
            littleEndianBytes(byteCount),
            flags,
        ]

        if let diff {
            for file in diff.files {
                appendFileDigestChunks(file, nul: nul, into: &chunks)
            }
        }

        return foundationSha256Chunks(chunks: chunks)
    }

    /// 收集单个文件段的头信息与块原文字节至摘要输入分片。
    private static func appendFileDigestChunks(_ file: DiffFile, nul: Data, into chunks: inout [Data]) {
        chunks.append(Data([1, file.isBinary ? 1 : 0]))
        chunks.append(Data((file.addedMode ?? "").utf8))
        chunks.append(nul)
        chunks.append(Data((file.deletedMode ?? "").utf8))
        chunks.append(nul)

        for header in file.headers {
            chunks.append(Data(header.utf8))
            chunks.append(nul)
        }

        for hunk in file.hunks {
            chunks.append(Data([2]))
            chunks.append(littleEndianBytes(hunk.oldStart))
            chunks.append(littleEndianBytes(hunk.newStart))
            chunks.append(Data(hunk.header.utf8))
            chunks.append(nul)
            chunks.append(hunk.rawContent)
            chunks.append(nul)
        }
    }

    /// 将整数编码为 8 字节小端数据，保证跨平台摘要字节稳定。
    private static func littleEndianBytes(_ value: Int) -> Data {
        var encoded = Int64(value).littleEndian
        return withUnsafeBytes(of: &encoded) { Data($0) }
    }
}

// MARK: - HistoryCommit + FFI

extension HistoryCommit {
    /// 转换为 Rust FFI 历史提交记录。
    package var ffiValue: FfiHistoryCommit {
        FfiHistoryCommit(
            id: id,
            tree: tree,
            parents: parents,
            author: author,
            authorEmail: authorEmail,
            authorTimestamp: Int64(authorDate.timeIntervalSince1970),
            committer: committer,
            committerEmail: committerEmail,
            commitTimestamp: Int64(commitDate.timeIntervalSince1970),
            message: message
        )
    }

    /// 从 Rust FFI 历史提交记录构造领域模型。
    package init(ffi commit: FfiHistoryCommit) {
        self.init(
            id: commit.id,
            tree: commit.tree,
            parents: commit.parents,
            author: commit.author,
            authorEmail: commit.authorEmail,
            authorDate: Date(timeIntervalSince1970: Double(commit.authorTimestamp)),
            committer: commit.committer,
            committerEmail: commit.committerEmail,
            commitDate: Date(timeIntervalSince1970: Double(commit.commitTimestamp)),
            message: commit.message
        )
    }
}

// MARK: - GitObjectID

/// 对象参数只接受十六进制，长度由仓库算法决定。
package enum GitObjectID {
    /// 拒绝空值、选项和修订表达式，允许 Git 支持的动态哈希长度。
    package static func isValid(_ value: String) -> Bool {
        value.utf8.count >= 4 && value.utf8.allSatisfy {
            (48 ... 57).contains($0) || (97 ... 102).contains($0)
        }
    }

    /// 仅接受完整的 40 位（SHA-1）或 64 位（SHA-256）小写十六进制对象哈希，供不可变缓存准入校验。
    package static func isFull(_ value: String) -> Bool {
        let count = value.utf8.count
        return (count == 40 || count == 64) && isValid(value)
    }
}
