import Foundation
import SpookyDomain

// MARK: - ConversationPackedWriter

/// 紧凑小端二进制顺序写入器：单次预分配后直接向原始内存写入，避免循环拼接与临时拷贝。
struct ConversationPackedWriter {
    /// 目标缓冲区基址指针。
    private let base: UnsafeMutableRawPointer

    /// 当前写入字节偏移。
    private var offset = 0

    /// 在已有预分配缓冲区上构造写入器。
    init(base: UnsafeMutableRawPointer) {
        self.base = base
    }

    /// 写入 1 字节无符号整数。
    mutating func writeUInt8(_ value: UInt8) {
        base.storeBytes(of: value, toByteOffset: offset, as: UInt8.self)
        offset += 1
    }

    /// 写入 4 字节小端无符号整数。
    mutating func writeUInt32(_ value: UInt32) {
        writeLE(value)
    }

    /// 写入 4 字节小端有符号整数。
    mutating func writeInt32(_ value: Int32) {
        writeLE(value)
    }

    /// 写入 8 字节小端有符号整数。
    mutating func writeInt64(_ value: Int64) {
        writeLE(value)
    }

    /// 写入 8 字节小端双精度浮点数。
    mutating func writeDouble(_ value: Double) {
        writeLE(value.bitPattern)
    }

    /// 写入 `u32` 字节长度前缀与 UTF-8 原始字节。
    mutating func writeUTF8(_ string: String) {
        let utf8 = string.utf8
        writeUInt32(UInt32(utf8.count))

        guard !utf8.isEmpty else {
            return
        }

        let copied = utf8.withContiguousStorageIfAvailable { storage -> Bool in
            guard let srcBase = storage.baseAddress else {
                return false
            }

            base.advanced(by: offset).copyMemory(from: srcBase, byteCount: storage.count)
            offset += storage.count
            return true
        } ?? false

        if !copied {
            for byte in utf8 {
                base.storeBytes(of: byte, toByteOffset: offset, as: UInt8.self)
                offset += 1
            }
        }
    }

    /// 写入可选 UTF-8 字符串：`nil` 写入 `UInt32.max`，非空写入长度前缀与原始字节。
    mutating func writeOptionalUTF8(_ string: String?) {
        guard let string else {
            writeUInt32(UInt32.max)
            return
        }

        writeUTF8(string)
    }

    /// 将定长小端整数拷贝至当前写入偏移并推进游标。
    private mutating func writeLE(_ value: some FixedWidthInteger) {
        var littleEndian = value.littleEndian

        withUnsafeBytes(of: &littleEndian) { src in
            guard let srcBase = src.baseAddress else {
                return
            }

            base.advanced(by: offset).copyMemory(from: srcBase, byteCount: src.count)
        }

        offset += MemoryLayout.size(ofValue: littleEndian)
    }
}

// MARK: - ConversationPackedReader

/// 紧凑小端二进制顺序读取器：带越界保护的非对齐安全读取。
struct ConversationPackedReader {
    /// 只读字节缓冲视图。
    private let buffer: UnsafeRawBufferPointer

    /// 当前读取字节偏移。
    private var offset = 0

    /// 在字节缓冲区上构造读取器。
    init(buffer: UnsafeRawBufferPointer) {
        self.buffer = buffer
    }

    /// 读取 1 字节无符号整数。
    mutating func readUInt8() -> UInt8? {
        guard offset < buffer.count else {
            return nil
        }

        let value = buffer[offset]
        offset += 1
        return value
    }

    /// 读取 4 字节小端无符号整数。
    mutating func readUInt32() -> UInt32? {
        guard offset + 4 <= buffer.count else {
            return nil
        }

        let value = UInt32(littleEndian: buffer.loadUnaligned(fromByteOffset: offset, as: UInt32.self))
        offset += 4
        return value
    }

    /// 读取 8 字节小端双精度浮点数。
    mutating func readDouble() -> Double? {
        guard offset + 8 <= buffer.count else {
            return nil
        }

        let bits = UInt64(littleEndian: buffer.loadUnaligned(fromByteOffset: offset, as: UInt64.self))
        offset += 8
        return Double(bitPattern: bits)
    }

    /// 读取可选 UTF-8 长度前缀字符串：`UInt32.max` 返回 `Some(nil)`，截断返回 `nil`。
    mutating func readOptionalUTF8() -> String?? {
        guard let rawLength = readUInt32() else {
            return nil
        }

        if rawLength == UInt32.max {
            return .some(nil)
        }

        let length = Int(rawLength)

        guard offset + length <= buffer.count else {
            return nil
        }

        let slice = UnsafeRawBufferPointer(rebasing: buffer[offset ..< (offset + length)])
        offset += length
        return .some(String(decoding: slice, as: UTF8.self))
    }
}

// MARK: - ConversationPackedCodec

/// Pull Request 讨论时间线与代码评审锚定热路径的紧凑二进制编解码器。
enum ConversationPackedCodec {
    /// 预分配定长缓冲区并执行顺序写入。
    fileprivate static func buildBuffer(
        byteCount: Int,
        _ write: (inout ConversationPackedWriter) -> Void
    ) -> Data {
        var data = Data(count: byteCount)

        data.withUnsafeMutableBytes { rawBuffer in
            guard let base = rawBuffer.baseAddress else {
                return
            }

            var writer = ConversationPackedWriter(base: base)
            write(&writer)
        }

        return data
    }

    /// 按下标数组从原切片回拼子数组，下标越界返回 `nil`。
    fileprivate static func readIndexedSlice<Element>(
        from reader: inout ConversationPackedReader,
        source: [Element]
    ) -> [Element]? {
        guard let count = reader.readUInt32().map(Int.init) else {
            return nil
        }

        var result: [Element] = []
        result.reserveCapacity(count)

        for _ in 0 ..< count {
            guard
                let index = reader.readUInt32().map(Int.init),
                source.indices.contains(index)
            else {
                return nil
            }

            result.append(source[index])
        }

        return result
    }
}

// MARK: - Timeline Packing

extension ConversationPackedCodec {
    /// 打包时间线事件列表供 `ffiPrGroupTimelineEventsPacked` 消费。
    static func encodeEvents(_ events: [PullRequestEvent]) -> Data {
        buildBuffer(byteCount: encodedEventSectionSize(events)) { writer in
            writeEventSection(events, to: &writer)
        }
    }

    /// 按 Rust 返回的纯下标计划回拼聚合事件组列表。
    static func decodeEventGroups(
        _ data: Data,
        events: [PullRequestEvent]
    ) -> [HeadlessPullRequestTimelineEventGroup] {
        data.withUnsafeBytes { rawBuffer in
            var reader = ConversationPackedReader(buffer: rawBuffer)
            return decodeEventGroupList(from: &reader, events: events)
        }
    }

    /// 打包完整讨论时间线输入供 `ffiPrBuildTimelinePacked` 消费。
    static func encodeTimeline(
        comments: [PullRequestComment],
        events: [PullRequestEvent],
        reviewThreads: [PullRequestReviewThread],
        commits: [HistoryCommit],
        dayStarts: [Date]
    ) -> Data {
        let totalBytes =
            4 + comments.count * 8
                + encodedEventSectionSize(events)
                + 4 + reviewThreads.count * 8
                + 4 + commits.count * 16

        return buildBuffer(byteCount: totalBytes) { writer in
            writeTimelinePayload(
                comments: comments,
                events: events,
                reviewThreads: reviewThreads,
                commits: commits,
                dayStarts: dayStarts,
                to: &writer
            )
        }
    }

    /// 按 Rust 返回的四路归并纯下标计划回拼完整讨论时间线条目。
    static func decodeTimeline(
        _ data: Data,
        comments: [PullRequestComment],
        events: [PullRequestEvent],
        reviewThreads: [PullRequestReviewThread],
        commits: [HistoryCommit]
    ) -> [HeadlessPullRequestTimelineEntry] {
        data.withUnsafeBytes { rawBuffer in
            var reader = ConversationPackedReader(buffer: rawBuffer)
            return decodeTimelineEntries(
                from: &reader,
                comments: comments,
                events: events,
                reviewThreads: reviewThreads,
                commits: commits
            )
        }
    }

    /// 计算事件段编码后的精确字节数。
    private static func encodedEventSectionSize(_ events: [PullRequestEvent]) -> Int {
        var total = 4

        for event in events {
            total += 9

            switch event.kind {
            case .labeled(let label), .unlabeled(let label):
                total += 8 + label.name.utf8.count

                if let actor = event.actor {
                    total += actor.username.utf8.count
                }

            default:
                break
            }
        }

        return total
    }

    /// 将事件列表写入紧凑小端二进制事件段。
    private static func writeEventSection(
        _ events: [PullRequestEvent],
        to writer: inout ConversationPackedWriter
    ) {
        writer.writeUInt32(UInt32(events.count))

        for event in events {
            writer.writeDouble(event.createdAt.timeIntervalSince1970)

            switch event.kind {
            case .labeled(let label):
                writer.writeUInt8(1)
                writer.writeOptionalUTF8(event.actor?.username)
                writer.writeUTF8(label.name)

            case .unlabeled(let label):
                writer.writeUInt8(2)
                writer.writeOptionalUTF8(event.actor?.username)
                writer.writeUTF8(label.name)

            default:
                writer.writeUInt8(0)
            }
        }
    }

    /// 顺序写入完整讨论时间线的四个输入分段。
    private static func writeTimelinePayload(
        comments: [PullRequestComment],
        events: [PullRequestEvent],
        reviewThreads: [PullRequestReviewThread],
        commits: [HistoryCommit],
        dayStarts: [Date],
        to writer: inout ConversationPackedWriter
    ) {
        writer.writeUInt32(UInt32(comments.count))

        for comment in comments {
            writer.writeDouble(comment.createdAt.timeIntervalSince1970)
        }

        writeEventSection(events, to: &writer)

        writer.writeUInt32(UInt32(reviewThreads.count))

        for thread in reviewThreads {
            let ts = thread.comments.first?.createdAt.timeIntervalSince1970 ?? -Double.infinity
            writer.writeDouble(ts)
        }

        writer.writeUInt32(UInt32(commits.count))

        for index in commits.indices {
            let commitSecs = commits[index].commitDate.timeIntervalSince1970
            let daySecs = index < dayStarts.count
                ? dayStarts[index].timeIntervalSince1970
                : floor(commitSecs / 86_400.0) * 86_400.0
            writer.writeDouble(commitSecs)
            writer.writeDouble(daySecs)
        }
    }

    /// 从读取器解码事件组列表。
    private static func decodeEventGroupList(
        from reader: inout ConversationPackedReader,
        events: [PullRequestEvent]
    ) -> [HeadlessPullRequestTimelineEventGroup] {
        guard let groupCount = reader.readUInt32().map(Int.init) else {
            return []
        }

        var groups: [HeadlessPullRequestTimelineEventGroup] = []
        groups.reserveCapacity(groupCount)

        for _ in 0 ..< groupCount {
            guard let group = decodeSingleEventGroup(from: &reader, events: events) else {
                return []
            }

            groups.append(group)
        }

        return groups
    }

    /// 从读取器解码四路归并后的完整时间线条目数组。
    private static func decodeTimelineEntries(
        from reader: inout ConversationPackedReader,
        comments: [PullRequestComment],
        events: [PullRequestEvent],
        reviewThreads: [PullRequestReviewThread],
        commits: [HistoryCommit]
    ) -> [HeadlessPullRequestTimelineEntry] {
        guard let itemCount = reader.readUInt32().map(Int.init) else {
            return []
        }

        var entries: [HeadlessPullRequestTimelineEntry] = []
        entries.reserveCapacity(itemCount)

        for _ in 0 ..< itemCount {
            guard
                let entry = decodeSingleTimelineEntry(
                    from: &reader,
                    comments: comments,
                    events: events,
                    reviewThreads: reviewThreads,
                    commits: commits
                )
            else {
                return []
            }

            entries.append(entry)
        }

        return entries
    }

    /// 从读取器解码单条时间线记录。
    private static func decodeSingleTimelineEntry(
        from reader: inout ConversationPackedReader,
        comments: [PullRequestComment],
        events: [PullRequestEvent],
        reviewThreads: [PullRequestReviewThread],
        commits: [HistoryCommit]
    ) -> HeadlessPullRequestTimelineEntry? {
        guard let tag = reader.readUInt8() else {
            return nil
        }

        switch tag {
        case 0:
            guard
                let idx = reader.readUInt32().map(Int.init),
                comments.indices.contains(idx)
            else {
                return nil
            }

            return .comment(comments[idx])

        case 1:
            return decodeSingleEventGroup(from: &reader, events: events).map { .event($0) }

        case 2:
            guard
                let idx = reader.readUInt32().map(Int.init),
                reviewThreads.indices.contains(idx)
            else {
                return nil
            }

            return .reviewThread(reviewThreads[idx])

        case 3:
            guard
                let daySecs = reader.readDouble(),
                let dateSecs = reader.readDouble(),
                let groupCommits = readIndexedSlice(from: &reader, source: commits)
            else {
                return nil
            }

            return .commitGroup(
                HeadlessPullRequestCommitGroup(
                    day: Date(timeIntervalSince1970: daySecs),
                    date: Date(timeIntervalSince1970: dateSecs),
                    commits: groupCommits
                )
            )

        default:
            return nil
        }
    }

    /// 从读取器解码单个聚合事件组并按原事件下标回拼。
    private static func decodeSingleEventGroup(
        from reader: inout ConversationPackedReader,
        events: [PullRequestEvent]
    ) -> HeadlessPullRequestTimelineEventGroup? {
        guard
            let firstIDx = reader.readUInt32().map(Int.init),
            events.indices.contains(firstIDx),
            let groupEvents = readIndexedSlice(from: &reader, source: events),
            let addedEvents = readIndexedSlice(from: &reader, source: events),
            let removedEvents = readIndexedSlice(from: &reader, source: events)
        else {
            return nil
        }

        let addedLabels = addedEvents.compactMap { event -> PullRequestLabel? in
            if case .labeled(let label) = event.kind {
                return label
            }

            return nil
        }
        let removedLabels = removedEvents.compactMap { event -> PullRequestLabel? in
            if case .unlabeled(let label) = event.kind {
                return label
            }

            return nil
        }

        let first = events[firstIDx]

        return HeadlessPullRequestTimelineEventGroup(
            id: first.id,
            actor: first.actor,
            createdAt: first.createdAt,
            events: groupEvents,
            addedLabels: addedLabels,
            removedLabels: removedLabels
        )
    }
}

// MARK: - Review Thread Packing

extension ConversationPackedCodec {
    /// 打包变更集文件引用与评审线程路径元数据，供 `ffiPrFileReviewCommentCountsPacked` 消费。
    static func encodeFileReviewCommentCounts<Files: Collection>(
        files: Files,
        path: (Files.Element) -> String,
        originalPath: (Files.Element) -> String?,
        reviewThreads: [PullRequestReviewThread]
    ) -> Data {
        var totalBytes = 8

        for file in files {
            totalBytes += 8 + path(file).utf8.count + (originalPath(file)?.utf8.count ?? 0)
        }

        for thread in reviewThreads {
            totalBytes +=
                12
                + thread.location.path.utf8.count
                + (thread.location.originalPath?.utf8.count ?? 0)
        }

        return buildBuffer(byteCount: totalBytes) { writer in
            writer.writeUInt32(UInt32(files.count))

            for file in files {
                writer.writeUTF8(path(file))
                writer.writeOptionalUTF8(originalPath(file))
            }

            writer.writeUInt32(UInt32(reviewThreads.count))

            for thread in reviewThreads {
                writer.writeUTF8(thread.location.path)
                writer.writeOptionalUTF8(thread.location.originalPath)
                writer.writeUInt32(UInt32(thread.comments.count))
            }
        }
    }

    /// 打包单文件与评审线程路径元数据，供 `ffiPrMatchingThreadIndicesPacked` 消费。
    static func encodeMatchingThreads(
        path: String,
        originalPath: String?,
        reviewThreads: [PullRequestReviewThread]
    ) -> Data {
        var totalBytes = 12 + path.utf8.count + (originalPath?.utf8.count ?? 0)

        for thread in reviewThreads {
            totalBytes +=
                8
                + thread.location.path.utf8.count
                + (thread.location.originalPath?.utf8.count ?? 0)
        }

        return buildBuffer(byteCount: totalBytes) { writer in
            writer.writeUTF8(path)
            writer.writeOptionalUTF8(originalPath)
            writer.writeUInt32(UInt32(reviewThreads.count))

            for thread in reviewThreads {
                writer.writeUTF8(thread.location.path)
                writer.writeOptionalUTF8(thread.location.originalPath)
            }
        }
    }

    /// 打包线程位置标志与各补丁块有效行号，供 `ffiPrAnchorThreadIndicesPacked` 消费。
    static func encodeAnchorThreads<Hunks: Collection, Lines: Collection>(
        hunks: Hunks,
        linesOf: (Hunks.Element) -> Lines,
        oldNumberOf: (Lines.Element) -> Int?,
        newNumberOf: (Lines.Element) -> Int?,
        threads: [PullRequestReviewThread],
        isUnified: Bool
    ) -> Data {
        let shouldEncodeHunks = isUnified && !hunks.isEmpty
        var totalBytes = 9 + threads.count * 9

        if shouldEncodeHunks {
            for hunk in hunks {
                totalBytes += encodedAnchorHunkSize(
                    lines: linesOf(hunk),
                    oldNumberOf: oldNumberOf,
                    newNumberOf: newNumberOf
                )
            }
        }

        return buildBuffer(byteCount: totalBytes) { writer in
            writer.writeUInt8(isUnified ? 1 : 0)
            writer.writeUInt32(UInt32(threads.count))

            for thread in threads {
                writeAnchorThreadMeta(thread.location, to: &writer)
            }

            guard shouldEncodeHunks else {
                writer.writeUInt32(0)
                return
            }

            writer.writeUInt32(UInt32(hunks.count))

            for hunk in hunks {
                writeAnchorHunkLines(
                    lines: linesOf(hunk),
                    oldNumberOf: oldNumberOf,
                    newNumberOf: newNumberOf,
                    to: &writer
                )
            }
        }
    }

    /// 按 Rust 返回的锚定下标计划回拼文件头与各补丁块线程列表。
    static func decodeAnchoredThreads(
        _ data: Data,
        hunkIDs: [Int],
        threads: [PullRequestReviewThread]
    ) -> HeadlessAnchoredReviewThreads {
        data.withUnsafeBytes { rawBuffer in
            var reader = ConversationPackedReader(buffer: rawBuffer)
            return decodeAnchoredThreadsPayload(from: &reader, hunkIDs: hunkIDs, threads: threads)
        }
    }

    /// 计算单个补丁块双侧有效行号段编码后的字节数。
    private static func encodedAnchorHunkSize<Lines: Collection>(
        lines: Lines,
        oldNumberOf: (Lines.Element) -> Int?,
        newNumberOf: (Lines.Element) -> Int?
    ) -> Int {
        var size = 8

        for line in lines {
            if oldNumberOf(line) != nil {
                size += 4
            }

            if newNumberOf(line) != nil {
                size += 4
            }
        }

        return size
    }

    /// 写入单条线程的 9 字节极轻锚定元数据（无任何字符串）。
    private static func writeAnchorThreadMeta(
        _ loc: PullRequestCodeLocation,
        to writer: inout ConversationPackedWriter
    ) {
        var flags: UInt8 = 0

        if loc.startLine != nil { flags |= 1 << 0 }
        if loc.endLine != nil { flags |= 1 << 1 }
        if loc.side == .right { flags |= 1 << 2 }
        if loc.isFileLevel { flags |= 1 << 3 }
        if loc.isOutdated { flags |= 1 << 4 }

        writer.writeInt32(Int32(clamping: loc.startLine ?? 0))
        writer.writeInt32(Int32(clamping: loc.endLine ?? 0))
        writer.writeUInt8(flags)
    }

    /// 写入单个补丁块的旧侧与新侧有效行号序列。
    private static func writeAnchorHunkLines<Lines: Collection>(
        lines: Lines,
        oldNumberOf: (Lines.Element) -> Int?,
        newNumberOf: (Lines.Element) -> Int?,
        to writer: inout ConversationPackedWriter
    ) {
        var oldCount: UInt32 = 0
        var newCount: UInt32 = 0

        for line in lines {
            if oldNumberOf(line) != nil { oldCount += 1 }
            if newNumberOf(line) != nil { newCount += 1 }
        }

        writer.writeUInt32(oldCount)

        for line in lines {
            if let oldNum = oldNumberOf(line) {
                writer.writeInt32(Int32(clamping: oldNum))
            }
        }

        writer.writeUInt32(newCount)

        for line in lines {
            if let newNum = newNumberOf(line) {
                writer.writeInt32(Int32(clamping: newNum))
            }
        }
    }

    /// 从读取器解码文件头与各补丁块的锚定线程分组。
    private static func decodeAnchoredThreadsPayload(
        from reader: inout ConversationPackedReader,
        hunkIDs: [Int],
        threads: [PullRequestReviewThread]
    ) -> HeadlessAnchoredReviewThreads {
        guard let headerThreads = readIndexedSlice(from: &reader, source: threads) else {
            return HeadlessAnchoredReviewThreads(headerThreads: [], hunkThreads: [])
        }

        guard let hunkCount = reader.readUInt32().map(Int.init) else {
            return HeadlessAnchoredReviewThreads(headerThreads: headerThreads, hunkThreads: [])
        }

        var hunkThreads: [HeadlessHunkAnchoredThreads] = []
        hunkThreads.reserveCapacity(hunkCount)

        for hunkIndex in 0 ..< hunkCount {
            guard
                hunkIDs.indices.contains(hunkIndex),
                let matched = readIndexedSlice(from: &reader, source: threads)
            else {
                return HeadlessAnchoredReviewThreads(headerThreads: headerThreads, hunkThreads: [])
            }

            hunkThreads.append(
                HeadlessHunkAnchoredThreads(hunkID: hunkIDs[hunkIndex], threads: matched)
            )
        }

        return HeadlessAnchoredReviewThreads(
            headerThreads: headerThreads,
            hunkThreads: hunkThreads
        )
    }
}
