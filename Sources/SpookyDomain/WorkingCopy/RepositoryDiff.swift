import Foundation
import SpookyCoreBindings

// MARK: - DiffSide

/// 工作区详情的两个比较方向。
public enum DiffSide: String, Sendable, CaseIterable {
    /// 暂存区相对 HEAD。
    case staged

    /// 工作区相对暂存区。
    case unstaged
}

// MARK: - DiffOptions

/// Diff 的显示选项：上下文行数、显示整个文件与忽略空白，工作区与历史共用。
public struct DiffOptions: Sendable, Equatable {
    /// 上下文行数的可选档位。
    public static let contextChoices = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 15, 25, 50]

    /// 未设置偏好时的上下文行数。
    public static let defaultContextLines = 7

    /// 按单次补丁计算的大 Diff 默认阈值，单位为 kB（按 1000 字节换算）。
    public static let defaultWarningKilobytes = 20_000

    /// 显示整个文件时的上下文行数：改动前后 10 万行以内的内容都会显示，不超过这个行数的文件因此只有一块。
    package static let entireFileContext = 100_000

    /// 改动前后保留的上下文行数；不足 1 行的补丁无法按块写回，按 1 行处理。
    public var contextLines: Int

    /// 显示整个文件，此时不看上下文行数。
    public var showsEntireFile: Bool

    /// 忽略所有空白差异。
    public var ignoresWhitespace: Bool

    /// 传给 git diff 的上下文与空白参数。
    package var arguments: [String] {
        let context = showsEntireFile ? Self.entireFileContext : max(1, contextLines)
        return ["--unified=\(context)"] + (ignoresWhitespace ? ["--ignore-all-space"] : [])
    }

    /// 转换为 Rust FFI Diff 选项记录。
    package var ffiValue: FfiDiffOptions {
        FfiDiffOptions(
            contextLines: Int32(clamping: contextLines),
            showsEntireFile: showsEntireFile,
            ignoresWhitespace: ignoresWhitespace
        )
    }

    /// 创建选项，默认值即工作区 Diff 的固定格式。
    public init(
        contextLines: Int = Self.defaultContextLines,
        showsEntireFile: Bool = false,
        ignoresWhitespace: Bool = false
    ) {
        self.contextLines = contextLines
        self.showsEntireFile = showsEntireFile
        self.ignoresWhitespace = ignoresWhitespace
    }
}

// MARK: - WorkingCopyError

/// 补丁操作失败的明确类别，显示文案由 App 本地化。
public enum WorkingCopyError: Error, Sendable, Equatable {
    /// 文件或暂存区已经偏离生成补丁时的快照。
    case staleSnapshot

    /// 补丁结构或行数不符合统一 diff 格式。
    case malformedDiff

    /// 当前选择没有可应用的文本改动。
    case invalidSelection

    /// 目录或子模块不能当作普通文件丢弃。
    case unsupportedFile

    /// 忽略空白时选中的行在逐字节的 Diff 里不是同一批改动，不能据此生成补丁。
    case whitespaceMismatch
}

// MARK: - DiffLine

/// 一行 diff 的原始字节与两侧行号，显示解码不影响补丁内容。
public struct DiffLine: Sendable, Equatable, Identifiable {
    /// 块内稳定序号。
    public let id: Int

    /// 空格、加号或减号。
    public let prefix: UInt8

    /// 不含 diff 前缀与换行符的内容，CRLF 的 CR 保留。
    public let content: Data

    /// 旧版行号；新增行为空。
    public let oldNumber: Int?

    /// 新版行号；删除行为空。
    public let newNumber: Int?

    /// 组合补丁的全部父前缀与列号；普通补丁没有此数据。
    public var combined: CombinedDiffLine? = nil

    /// 原文件此行没有末尾换行。
    public var noNewline = false

    /// 只有增删行可以参与按行操作。
    public var isChange: Bool { prefix == 43 || prefix == 45 }
}

extension DiffLine {
    /// 创建一行未改动的上下文行，供补丁之外补出的行使用，例如两栏 Diff 展开折叠段时补出的行。
    ///
    /// - Parameters:
    ///   - content: 这一行的内容，不含换行符。
    ///   - id: 所在块内的序号。
    ///   - oldNumber: 旧版行号。
    ///   - newNumber: 新版行号。
    package init(context content: Data, id: Int, oldNumber: Int, newNumber: Int) {
        self.init(id: id, prefix: 32, content: content, oldNumber: oldNumber, newNumber: newNumber)
    }
}

// MARK: - DiffHunk

/// 一块带上下文的文本改动。
public struct DiffHunk: Sendable, Equatable, Identifiable {
    /// 文件内的块序号。
    public let id: Int

    /// Git 原始块标题，包含函数上下文。
    public let header: String

    /// 旧版范围起点。
    public let oldStart: Int

    /// 新版范围起点。
    public let newStart: Int

    /// 包含上下文与增删的行序列。
    public let lines: [DiffLine]

    /// 块头、全部前缀与内容、LF 及无换行标记的原始字节，不含邻块或文件扩展头。
    public var rawContent = Data()

    /// 组合块按父提交顺序排列范围，最后一项为结果侧；组合块只供读取。
    public var combinedRanges: [CombinedDiffRange]? = nil

    /// 创建差异块。
    package init(
        id: Int,
        header: String,
        oldStart: Int,
        newStart: Int,
        lines: [DiffLine],
        rawContent: Data = Data(),
        combinedRanges: [CombinedDiffRange]? = nil
    ) {
        self.id = id
        self.header = header
        self.oldStart = oldStart
        self.newStart = newStart
        self.lines = lines
        self.rawContent = rawContent
        self.combinedRanges = combinedRanges
    }
}

// MARK: - DiffFile

/// 一个文件的单个 diff 段；类型变化可能产生删除和新增两个段。
public struct DiffFile: Sendable, Equatable, Identifiable {
    /// 补丁内段序号。
    public let id: Int

    /// Git 原始扩展头，用于对象哈希和补丁写回。
    public let headers: [String]

    /// 从扩展头一次解析的文件摘要信息。
    public let metadata: DiffFileMetadata

    /// 二进制内容只显示提示。
    public let isBinary: Bool

    /// 新增文件模式，旧侧不存在时使用。
    public let addedMode: String?

    /// 删除文件模式，新侧不存在时使用。
    public let deletedMode: String?

    /// 可选择的文本改动块。
    public let hunks: [DiffHunk]

    /// `index` 头里两侧的完整对象哈希；一侧不存在（全零哈希）或没有 `index` 头时为空。
    public var objectIDs: (old: String?, new: String?) {
        guard let line = headers.first(where: { $0.hasPrefix("index ") }) else {
            return (nil, nil)
        }

        // 格式为 “index <旧>..<新>[ <模式>]”，组合 Diff 的多个旧哈希不用于图片两侧。
        let range = line.dropFirst(6).split(separator: " ").first ?? ""
        let parts = range.components(separatedBy: "..")

        guard parts.count == 2 else {
            return (nil, nil)
        }

        let ids = parts.map { id in
            id.allSatisfy { $0 == "0" } || id.contains(",") ? nil : id
        }

        return (ids[0], ids[1])
    }
}

// MARK: - RepositoryDiff

/// 一次单文件 diff 的解析结果，保留多个段以表示类型变化。
public struct RepositoryDiff: Sendable, Equatable {
    /// 文件段按 Git 输出顺序排列。
    public let files: [DiffFile]

    /// 严格解析字节行，不从含歧义的 diff 头中猜测路径。
    public init(patch: Data) throws {
        let parsed: FfiParsedDiff

        do {
            parsed = try SpookyCoreBindings.parseRepositoryDiff(patch: patch)
        } catch let error as FfiWorkingCopyError {
            throw WorkingCopyError(ffi: error)
        }

        self.init(patch: patch, parsed: parsed)
    }

    /// 根据已解析的 FFI 平面缓冲区与原补丁字节构造 `RepositoryDiff`，供工作区与提交 Diff 复用。
    package init(patch: Data, parsed: FfiParsedDiff) {
        if parsed.files.isEmpty {
            files = []
            return
        }

        // 联合读取原补丁字节与 36 字节定长平面缓冲区，单遍切片构造模型并保证所有 Data 的 startIndex 为 0。
        files = patch.withUnsafeBytes { patchBuffer in
            parsed.linesBlob.withUnsafeBytes { blobBuffer in
                let context = DiffDecodeContext(
                    patchBase: patchBuffer.baseAddress,
                    patchCount: patchBuffer.count,
                    blobBase: blobBuffer.baseAddress,
                    blobCount: blobBuffer.count,
                    combinedLines: parsed.combinedLines
                )

                return parsed.files.map { file in
                    Self.makeDiffFile(from: file, context: context)
                }
            }
        }
    }

    /// 从选中块生成目标文件补丁，非连续行与无换行末行保持原始字节。
    public func patch(
        path: String,
        file index: Int,
        hunk hunkIndex: Int,
        selectedLines: Set<Int>,
        reverse: Bool
    ) throws -> Data {
        guard
            files.indices.contains(index),
            files[index].hunks.indices.contains(hunkIndex)
        else {
            throw WorkingCopyError.invalidSelection
        }

        let file = files[index]
        let hunk = file.hunks[hunkIndex]
        let ffiHunk = hunk.ffiPatchHunkInput(in: file)

        do {
            return try SpookyCoreBindings.buildHunkPatch(
                path: path,
                hunk: ffiHunk,
                selectedLines: selectedLines.map(Int64.init),
                reverse: reverse
            )
        } catch let error as FfiWorkingCopyError {
            throw WorkingCopyError(ffi: error)
        }
    }

    /// 在逐字节的 Diff 中找出与显示行相同的改动行，供忽略空白时生成补丁。
    ///
    /// 删除行按旧行号、新增行按新行号对应，内容必须逐字节相同，且全部落在同一块中。
    ///
    /// - Parameter lines: 忽略空白的 Diff 中选中的改动行。
    /// - Returns: 本 Diff 中对应的块序号与行序号；任何一行对应不上时为空。
    public func matchingChanges(of lines: [DiffLine]) -> (hunk: Int, lines: Set<Int>)? {
        guard files.count == 1, !lines.isEmpty else {
            return nil
        }

        let ffiHunks = files[0].hunks.map { hunk in
            FfiMatchHunkInput(
                id: Int64(hunk.id),
                lines: hunk.lines.map(\.ffiMatchLineInput),
                isCombined: hunk.combinedRanges != nil
            )
        }

        let ffiLines = lines.map(\.ffiMatchLineInput)

        guard let matched = SpookyCoreBindings.matchDiffChanges(hunks: ffiHunks, lines: ffiLines) else {
            return nil
        }

        // UniFFI 生成的字段使用小写尾缀，格式化的缩写规则不能改动这两处读取
        // swiftformat:disable:next acronyms
        let hunk = Int(matched.hunkId)

        // swiftformat:disable:next acronyms
        let lineIDs = Set(matched.lineIds.map(Int.init))

        return (hunk: hunk, lines: lineIDs)
    }
}

// MARK: - Private

extension RepositoryDiff {
    /// 单遍解码 FFI Diff 所需的只读缓冲区上下文。
    private struct DiffDecodeContext {
        /// 原补丁字节首地址；空补丁时为空。
        let patchBase: UnsafeRawPointer?

        /// 原补丁总字节长度。
        let patchCount: Int

        /// 平面缓冲区首地址；零行补丁时为空。
        let blobBase: UnsafeRawPointer?

        /// 平面缓冲区总字节长度。
        let blobCount: Int

        /// 稀疏存储的组合 Diff 逐父行信息。
        let combinedLines: [FfiCombinedDiffLine]
    }

    /// 单条 `DiffLine` 在 `linesBlob` 中的定长编码字节步长（Little-Endian）。
    ///
    /// 单条 36 字节记录布局：
    /// - `[0..4]`：`id`（`UInt32`）
    /// - `[4..8]`：`contentStart`（`UInt32`）
    /// - `[8..12]`：`contentLen`（`UInt32`）
    /// - `[12..20]`：`oldNumber`（`Int64`，`-1` 表示为空）
    /// - `[20..28]`：`newNumber`（`Int64`，`-1` 表示为空）
    /// - `[28]`：`prefix`（`UInt8`）
    /// - `[29]`：`flags`（`UInt8`：`bit 0 = noNewline`，`bit 1 = hasCombined`）
    /// - `[30..32]`：`pad`（`UInt16`，固定为 `0`）
    /// - `[32..36]`：`combinedIndex`（`UInt32`，仅 `hasCombined` 置位时有效）
    private static let lineRecordStride = 36

    /// 平面缓冲区行标记位：末尾缺少换行符。
    private static let lineFlagNoNewline: UInt8 = 1 << 0

    /// 平面缓冲区行标记位：存在组合 Diff 逐父元数据。
    private static let lineFlagHasCombined: UInt8 = 1 << 1

    /// 从 FFI 文件段与缓冲区上下文构造文件 Diff 模型。
    private static func makeDiffFile(from file: FfiParsedDiffFile, context: DiffDecodeContext) -> DiffFile {
        DiffFile(
            id: Int(file.id),
            headers: file.headers,
            metadata: DiffFileMetadata(ffi: file.metadata),
            isBinary: file.isBinary,
            addedMode: file.addedMode,
            deletedMode: file.deletedMode,
            hunks: file.hunks.map { makeDiffHunk(from: $0, context: context) }
        )
    }

    /// 从 FFI 差异块与缓冲区上下文构造 DiffHunk，原始块内容与行正文均按边界安全切片。
    private static func makeDiffHunk(from hunk: FfiParsedDiffHunk, context: DiffDecodeContext) -> DiffHunk {
        let rawStart = Int(hunk.rawStart)
        let rawLen = Int(hunk.rawLen)
        let rawContent =
            if rawLen > 0, let patchBase = context.patchBase, rawStart + rawLen <= context.patchCount {
                Data(bytes: patchBase + rawStart, count: rawLen)
            } else {
                Data()
            }

        let combinedRanges = hunk.combinedRanges?.map {
            CombinedDiffRange(start: Int($0.start), count: Int($0.count))
        }

        return DiffHunk(
            id: Int(hunk.id),
            header: hunk.header,
            oldStart: Int(hunk.oldStart),
            newStart: Int(hunk.newStart),
            lines: decodeDiffLines(start: Int(hunk.lineStart), count: Int(hunk.lineCount), context: context),
            rawContent: rawContent,
            combinedRanges: combinedRanges
        )
    }

    /// 按块范围从 36 字节定长平面缓冲区单遍解码 `[DiffLine]`。
    private static func decodeDiffLines(start: Int, count: Int, context: DiffDecodeContext) -> [DiffLine] {
        guard count > 0, let blobBase = context.blobBase else {
            return []
        }

        let endByteOffset = (start + count) * lineRecordStride

        guard start >= 0, endByteOffset <= context.blobCount else {
            return []
        }

        var lines: [DiffLine] = []
        lines.reserveCapacity(count)
        var offset = start * lineRecordStride

        for _ in 0 ..< count {
            lines.append(decodeDiffLine(at: offset, blobBase: blobBase, context: context))
            offset += lineRecordStride
        }

        return lines
    }

    /// 从指定字节偏移读取单条 36 字节 Little-Endian 记录并构造 DiffLine。
    private static func decodeDiffLine(
        at offset: Int,
        blobBase: UnsafeRawPointer,
        context: DiffDecodeContext
    ) -> DiffLine {
        let lineID = Int(UInt32(littleEndian: blobBase.loadUnaligned(fromByteOffset: offset, as: UInt32.self)))
        let contentStart = Int(
            UInt32(littleEndian: blobBase.loadUnaligned(fromByteOffset: offset + 4, as: UInt32.self))
        )
        let contentLen = Int(
            UInt32(littleEndian: blobBase.loadUnaligned(fromByteOffset: offset + 8, as: UInt32.self))
        )
        let rawOldNumber = Int64(
            littleEndian: blobBase.loadUnaligned(fromByteOffset: offset + 12, as: Int64.self)
        )
        let rawNewNumber = Int64(
            littleEndian: blobBase.loadUnaligned(fromByteOffset: offset + 20, as: Int64.self)
        )
        let prefix = blobBase.load(fromByteOffset: offset + 28, as: UInt8.self)
        let flags = blobBase.load(fromByteOffset: offset + 29, as: UInt8.self)
        let combinedIndex = Int(
            UInt32(littleEndian: blobBase.loadUnaligned(fromByteOffset: offset + 32, as: UInt32.self))
        )

        let content =
            if contentLen > 0, let patchBase = context.patchBase, contentStart + contentLen <= context.patchCount {
                Data(bytes: patchBase + contentStart, count: contentLen)
            } else {
                Data()
            }

        let combined: CombinedDiffLine?

        if (flags & lineFlagHasCombined) != 0, context.combinedLines.indices.contains(combinedIndex) {
            let ffiCombined = context.combinedLines[combinedIndex]
            combined = CombinedDiffLine(
                prefixes: Array(ffiCombined.prefixes),
                numbers: ffiCombined.numbers.map(Int.init)
            )
        } else {
            combined = nil
        }

        return DiffLine(
            id: lineID,
            prefix: prefix,
            content: content,
            oldNumber: rawOldNumber >= 0 ? Int(rawOldNumber) : nil,
            newNumber: rawNewNumber >= 0 ? Int(rawNewNumber) : nil,
            combined: combined,
            noNewline: (flags & lineFlagNoNewline) != 0
        )
    }
}

// MARK: - FFI

extension DiffHunk {
    /// 构造重组块补丁所需的 Rust FFI 块输入记录，直接切片既有原始块内容而不重复解析。
    package func ffiPatchHunkInput(in file: DiffFile) -> FfiPatchHunkInput {
        FfiPatchHunkInput(
            oldStart: Int64(oldStart),
            newStart: Int64(newStart),
            isCombined: combinedRanges != nil,
            isSingleHunk: file.hunks.count == 1,
            addedMode: file.addedMode,
            deletedMode: file.deletedMode,
            rawContent: rawContent
        )
    }
}

extension DiffLine {
    /// 转换为忽略空白行匹配所需的 Rust FFI 输入记录。
    package var ffiMatchLineInput: FfiMatchLineInput {
        FfiMatchLineInput(
            id: Int64(id),
            prefix: prefix,
            content: content,
            oldNumber: oldNumber.map(Int64.init),
            newNumber: newNumber.map(Int64.init),
            isCombined: combined != nil
        )
    }
}

extension WorkingCopyError {
    /// 将 FFI 工作区错误映射为领域错误枚举。
    package init(ffi error: FfiWorkingCopyError) {
        switch error {
        case .StaleSnapshot:
            self = .staleSnapshot

        case .MalformedDiff:
            self = .malformedDiff

        case .InvalidSelection:
            self = .invalidSelection

        case .UnsupportedFile:
            self = .unsupportedFile

        case .WhitespaceMismatch:
            self = .whitespaceMismatch
        }
    }
}
