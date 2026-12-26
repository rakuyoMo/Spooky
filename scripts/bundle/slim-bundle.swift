// 打包瘦身辅助工具：在构建与打包阶段清理静态库冗余保活标记、收敛 UniFFI 绑定派发方式并无损精简 `.icns` 图标资源。
//
// 用法：
//   scripts/bundle/run-slim-bundle.sh allow-dead-strip <libspooky_ffi.a 路径>
//   scripts/bundle/run-slim-bundle.sh finalize-bindings <spooky_ffi.swift 输入路径> <输出分片目录>
//   scripts/bundle/run-slim-bundle.sh slim-icons <目标目录路径>

import AppKit
import Darwin
import Foundation

// MARK: - CLI

/// 输出错误说明并立即以非零状态码退出。
func fail(_ message: String) -> Never {
    FileHandle.standardError.write(Data("错误：\(message)\n".utf8))
    exit(1)
}

/// 打包瘦身过程中的格式、系统库或校验错误。
struct SlimError: Error, CustomStringConvertible {
    /// 面向终端输出的中文错误说明。
    let description: String

    /// 以中文错误说明构造异常。
    init(_ description: String) {
        self.description = description
    }
}

/// 根据子命令分发到静态库剥离、绑定分片收敛或图标精简入口。
func runCLI() {
    let args = CommandLine.arguments

    do {
        switch (args.count, args.dropFirst().first) {
        case (3, "allow-dead-strip"):
            try DeadStripProcessor.processArchive(at: URL(fileURLWithPath: args[2]))

        case (4, "finalize-bindings"):
            try BindingsFinalizer.processFile(
                at: URL(fileURLWithPath: args[2]),
                outputDirectory: URL(fileURLWithPath: args[3], isDirectory: true)
            )

        case (3, "slim-icons"):
            try IconSlimmer.processResources(at: URL(fileURLWithPath: args[2], isDirectory: true))

        default:
            fail("用法：slim-bundle <allow-dead-strip|finalize-bindings|slim-icons> <参数...>")
        }
    } catch {
        fail("\(error)")
    }
}

runCLI()

// MARK: - ByteCursor

/// 无对齐要求的整数与字符串读写辅助，避免 `ar` 成员 2 字节对齐引发未对齐访问异常。
private extension Data {
    /// 从指定偏移读取小端 `UInt16`。
    func readUInt16LE(at offset: Int) -> UInt16 {
        UInt16(self[offset]) | (UInt16(self[offset + 1]) << 8)
    }

    /// 向指定偏移写入小端 `UInt16`。
    mutating func writeUInt16LE(_ value: UInt16, at offset: Int) {
        self[offset] = UInt8(truncatingIfNeeded: value)
        self[offset + 1] = UInt8(truncatingIfNeeded: value >> 8)
    }

    /// 从指定偏移读取小端 `UInt32`。
    func readUInt32LE(at offset: Int) -> UInt32 {
        (0 ..< 4).reduce(0) { $0 | (UInt32(self[offset + $1]) << ($1 * 8)) }
    }

    /// 向指定偏移写入小端 `UInt32`。
    mutating func writeUInt32LE(_ value: UInt32, at offset: Int) {
        (0 ..< 4).forEach { self[offset + $0] = UInt8(truncatingIfNeeded: value >> ($0 * 8)) }
    }

    /// 从指定偏移读取大端 `UInt32`。
    func readUInt32BE(at offset: Int) -> UInt32 {
        (0 ..< 4).reduce(0) { ($0 << 8) | UInt32(self[offset + $1]) }
    }

    /// 向末尾追加大端 `UInt32`。
    mutating func appendUInt32BE(_ value: UInt32) {
        stride(from: 24, through: 0, by: -8).forEach { append(UInt8(truncatingIfNeeded: value >> $0)) }
    }

    /// 从指定偏移读取以 `\0` 截断的 ASCII 字符串，最长不超过 `maxLength` 字节。
    func readCString(at offset: Int, maxLength: Int) -> String {
        let slice = self[offset ..< Swift.min(offset + maxLength, count)]
        let end = slice.firstIndex(of: 0) ?? slice.endIndex
        return String(decoding: slice[..<end], as: UTF8.self)
    }
}

// MARK: - DeadStripProcessor

/// 清除 Mach-O 静态库中 FFI 符号与普通节的不可剥离标记，使链接器 `-dead_strip` 能剔除未调用的 Rust 模块。
private enum DeadStripProcessor {
    private static let archiveMagic = Data("!<arch>\n".utf8)
    private static let symbolNoDeadStrip: UInt16 = 0x0020
    private static let sectionNoDeadStrip: UInt32 = 0x1000_0000
    private static let strippableSectionTypes: Set<UInt32> = [0x0, 0x2, 0x3, 0x4, 0xb, 0xe]

    /// 原地清除归档内所有 64 位 Mach-O 目标成员的 FFI 保活标记，保持成员偏移与 `__.SYMDEF` 不变。
    static func processArchive(at url: URL) throws {
        var data = try Data(contentsOf: url)

        guard data.starts(with: archiveMagic) else {
            throw SlimError("静态库 “\(url.path)” 不是有效的 BSD ar 归档")
        }

        var cursor = archiveMagic.count
        var modified = false

        while cursor < data.count {
            guard cursor + 60 <= data.count, data[cursor + 58] == 0x60, data[cursor + 59] == 0x0a else {
                throw SlimError("归档成员头在偏移 \(cursor) 处无效或截断")
            }

            let arName = String(decoding: data[cursor ..< cursor + 16], as: UTF8.self)
            let sizeText = String(decoding: data[cursor + 48 ..< cursor + 58], as: UTF8.self).trimmingCharacters(in: .whitespaces)

            guard let memberSize = Int(sizeText), memberSize >= 0, cursor + 60 + memberSize <= data.count else {
                throw SlimError("归档成员大小在偏移 \(cursor) 处无效")
            }

            let memberEnd = cursor + 60 + memberSize
            var payloadStart = cursor + 60

            if arName.hasPrefix("#1/") {
                guard let nameLength = Int(arName.dropFirst(3).trimmingCharacters(in: .whitespaces)), nameLength >= 0, nameLength <= memberSize else {
                    throw SlimError("无效的扩展成员文件名长度 “\(arName)”")
                }

                payloadStart += nameLength
            }

            if memberEnd - payloadStart >= 32, data.readUInt32LE(at: payloadStart) == 0xfeed_facf {
                modified = try clearObjectFlags(in: &data, range: payloadStart ..< memberEnd) || modified
            }

            // BSD `ar` 按 2 字节偶对齐填充奇数长度的成员。
            cursor = memberEnd + (memberSize % 2)
        }

        if modified { try data.write(to: url) }
    }

    /// 遍历单个 64 位 Mach-O 目标文件的加载命令，分别清理普通节属性与目标 FFI 符号标记。
    private static func clearObjectFlags(in data: inout Data, range: Range<Int>) throws -> Bool {
        let commandCount = Int(data.readUInt32LE(at: range.lowerBound + 16))
        let commandsEnd = range.lowerBound + 32 + Int(data.readUInt32LE(at: range.lowerBound + 20))

        guard commandsEnd <= range.upperBound else {
            throw SlimError("Mach-O 加载命令超出目标成员范围")
        }

        var offset = range.lowerBound + 32
        var modified = false

        for _ in 0 ..< commandCount {
            guard offset + 8 <= commandsEnd else {
                throw SlimError("Mach-O 加载命令头截断")
            }

            let command = data.readUInt32LE(at: offset)
            let size = Int(data.readUInt32LE(at: offset + 4))

            guard size >= 8, offset + size <= commandsEnd else {
                throw SlimError("Mach-O 加载命令大小非法")
            }

            if command == 0x19 { modified = try clearSegmentSections(in: &data, offset: offset, size: size) || modified }
            if command == 0x2 { modified = try clearSymtabSymbols(in: &data, objectRange: range, offset: offset, size: size) || modified }

            offset += size
        }

        return modified
    }

    /// 清除 `LC_SEGMENT_64` 中普通代码、常量与字面量节上的 `S_ATTR_NO_DEAD_STRIP`。
    private static func clearSegmentSections(in data: inout Data, offset: Int, size: Int) throws -> Bool {
        let count = size >= 72 ? Int(data.readUInt32LE(at: offset + 64)) : -1

        guard count >= 0, 72 + count * 80 <= size else {
            throw SlimError("LC_SEGMENT_64 长度或节头越界")
        }

        var modified = false

        for index in 0 ..< count {
            let sectOffset = offset + 72 + index * 80
            let flags = data.readUInt32LE(at: sectOffset + 64)
            let segname = data.readCString(at: sectOffset + 16, maxLength: 16)
            let sectname = data.readCString(at: sectOffset, maxLength: 16)

            guard (flags & sectionNoDeadStrip) != 0,
                strippableSectionTypes.contains(flags & 0xff),
                segname == "__TEXT" || segname == "__DATA" || segname == "__DATA_CONST",
                !["__mod_", "__objc_", "__swift", "__eh_frame", "__compact_unwind", "__thread_"].contains(where: { sectname.hasPrefix($0) })
            else {
                continue
            }

            data.writeUInt32LE(flags & ~sectionNoDeadStrip, at: sectOffset + 64)
            modified = true
        }

        return modified
    }

    /// 遍历 `LC_SYMTAB`，清除已定义外部 UniFFI 导出符号的 `N_NO_DEAD_STRIP` 位。
    private static func clearSymtabSymbols(in data: inout Data, objectRange: Range<Int>, offset: Int, size: Int) throws -> Bool {
        guard size >= 24 else {
            throw SlimError("LC_SYMTAB 长度不足")
        }

        let symStart = objectRange.lowerBound + Int(data.readUInt32LE(at: offset + 8))
        let nsyms = Int(data.readUInt32LE(at: offset + 12))
        let strStart = objectRange.lowerBound + Int(data.readUInt32LE(at: offset + 16))
        let strsize = Int(data.readUInt32LE(at: offset + 20))
        let strEnd = strStart + strsize

        guard symStart + nsyms * 16 <= objectRange.upperBound, strEnd <= objectRange.upperBound else {
            throw SlimError("符号表或字符串表超出目标成员范围")
        }

        var modified = false

        for index in 0 ..< nsyms {
            let entry = symStart + index * 16
            let desc = data.readUInt16LE(at: entry + 6)
            let stringIndex = Int(data.readUInt32LE(at: entry))

            // 仅处理非调试的已定义外部符号（`N_STAB == 0`、`N_TYPE == N_SECT`、`N_EXT == 1`）且带有保活位的 FFI 符号。
            guard (data[entry + 4] & 0xef) == 0x0f, (desc & symbolNoDeadStrip) != 0, stringIndex < strsize else {
                continue
            }

            let name = data.readCString(at: strStart + stringIndex, maxLength: strEnd - (strStart + stringIndex))

            if name.hasPrefix("_uniffi_") || name.hasPrefix("_ffi_spooky_ffi_") {
                data.writeUInt16LE(desc & ~symbolNoDeadStrip, at: entry + 6)
                modified = true
            }
        }

        return modified
    }
}

// MARK: - BindingsFinalizer

/// 将 UniFFI 绑定收敛为模块内共享可见性并切分为 16 个并行编译分片。
private enum BindingsFinalizer {
    /// 编译正则表达式的简写辅助。
    private static func rx(_ pattern: String) -> NSRegularExpression {
        try! NSRegularExpression(pattern: pattern)
    }

    /// 可见性替换规则：`topOnly` 为 `true` 时仅作用于顶层（`braceDepth == 0`），保留类型内部私有成员。
    private static let rules: [(topOnly: Bool, regex: NSRegularExpression, template: String)] = [
        (true, rx("^private\\s+extension\\b"), "extension"),
        (true, rx("^private\\s+(?=(?:func|let|var|struct|enum|indirect\\s+enum|class|final\\s+class|protocol|typealias)\\b)"), ""),
        (false, rx("^open class (Ffi[A-Za-z0-9_]+): \\1Protocol, @unchecked Sendable \\{$"), "package final class $1: @unchecked Sendable {"),
        (false, rx("^open class (Ffi[A-Za-z0-9_]+Impl): (Ffi[A-Za-z0-9_]+), @unchecked Sendable \\{$"), "package final class $1: $2, @unchecked Sendable {"),
        (false, rx("^([ \\t]*)open func "), "$1package func "),
        (false, rx("(?<!`)\\bpublic\\s+(?=(?:final\\s+class|class|struct|enum|indirect\\s+enum|actor|protocol|static\\s+(?:func|var|let)|convenience\\s+init|func|var|let|init|typealias|extension)\\b)"), "package "),
        (false, rx("^([ \\t]*)public([ \\t]*)$"), "$1package$2"),
        (false, rx("^([ \\t]*)fileprivate\\s+extension\\b"), "$1extension"),
        (false, rx("(?<!`)\\bfileprivate\\s+"), ""),
    ]

    /// 识别续行开头、续行结尾、独立属性与 `Sendable` 协议扩展。
    private static let contStartRegex = rx("^(?:[.?{:,)\\]]|->|(?:else|catch|while|where)\\b)")
    private static let contEndRegex = rx("(?:[,=:]|->|\\b(?:throws|rethrows|async|where|package|internal))$")
    private static let pureAttrRegex = rx("^@[A-Za-z_][A-Za-z0-9_]*(?:\\([^)]*\\))?$")
    private static let sendableExtRegex = rx("^extension\\s+[A-Za-z0-9_]+\\s*:\\s*Sendable\\s*\\{\\}$")

    /// 改写绑定可见性，剥离公共头部并按顶层声明均分写出 16 个分片文件。
    static func processFile(at inputURL: URL, outputDirectory: URL) throws {
        let source = try String(contentsOf: inputURL, encoding: .utf8)
        var lines = Array(stripTopHeader(from: source.components(separatedBy: "\n")))

        while let last = lines.last, ["", "// swiftlint:enable all"].contains(last.trimmingCharacters(in: .whitespaces)) {
            lines.removeLast()
        }

        let chunks = mergeSendableChunks(rewriteAndSplit(lines))
        let header = "// swiftlint:disable all\nimport Foundation\n#if canImport(spooky_ffiFFI)\nimport spooky_ffiFFI\n#endif\n\n"
        try FileManager.default.createDirectory(at: outputDirectory, withIntermediateDirectories: true)

        for (index, shardLines) in distributeIntoShards(chunks).enumerated() {
            let body = shardLines.joined(separator: "\n")
            let content = body.isEmpty ? header + "// swiftlint:enable all\n" : header + body + "\n\n// swiftlint:enable all\n"
            let shardURL = outputDirectory.appendingPathComponent(String(format: "SpookyCoreFFI_%02d.swift", index))
            try content.write(to: shardURL, atomically: true, encoding: .utf8)
        }
    }

    /// 剥离直到首个 `#if canImport(spooky_ffiFFI)` 对应 `#endif` 为止的顶部公共导入头部。
    private static func stripTopHeader(from lines: [String]) -> ArraySlice<String> {
        var depth = 0

        for (index, line) in lines.enumerated() {
            let t = line.trimmingCharacters(in: .whitespaces)

            if depth == 0, t.hasPrefix("#if canImport(spooky_ffiFFI)") {
                depth = 1
            } else if depth > 0, t.hasPrefix("#if ") || t.hasPrefix("#if(") {
                depth += 1
            } else if depth > 0, t.hasPrefix("#endif") {
                depth -= 1
                if depth == 0 { return lines[(index + 1)...] }
            }
        }

        return lines[...]
    }

    /// 跨行词法深度与块注释/字符串状态。
    private struct ScanState {
        /// 花括号、圆括号、方括号、条件编译指令、块注释与多行字符串嵌套深度。
        var brace = 0
        var paren = 0
        var bracket = 0
        var ifdef = 0
        var blockComment = 0
        var inMultiline = false

        /// 扫描单行 UTF-8 字节流以更新括号、块注释与字符串字面量深度。
        mutating func scan(_ text: String, trimmed: String) {
            if blockComment == 0, !inMultiline {
                ifdef += (trimmed.hasPrefix("#if ") || trimmed.hasPrefix("#if(") ? 1 : (trimmed.hasPrefix("#endif") ? -1 : 0))
            }

            let bytes = Array(text.utf8)
            var i = 0
            var inString = false

            while i < bytes.count {
                let b = bytes[i]
                let next = i + 1 < bytes.count ? bytes[i + 1] : 0
                let isTriple = b == 0x22 && next == 0x22 && i + 2 < bytes.count && bytes[i + 2] == 0x22

                if blockComment > 0 {
                    if (b == 0x2f && next == 0x2a) || (b == 0x2a && next == 0x2f) {
                        blockComment += (b == 0x2f ? 1 : -1)
                        i += 1
                    }
                } else if inMultiline || inString {
                    if b == 0x5c {
                        i += 1
                    } else if inMultiline, isTriple {
                        inMultiline = false
                        i += 2
                    } else if inString, b == 0x22 {
                        inString = false
                    }
                } else if b == 0x2f, next == 0x2f {
                    break
                } else if b == 0x2f, next == 0x2a {
                    blockComment += 1
                    i += 1
                } else if b == 0x22 {
                    inMultiline = isTriple
                    inString = !isTriple
                    i += (isTriple ? 2 : 0)
                } else {
                    brace += (b == 0x7b ? 1 : (b == 0x7d ? -1 : 0))
                    paren += (b == 0x28 ? 1 : (b == 0x29 ? -1 : 0))
                    bracket += (b == 0x5b ? 1 : (b == 0x5d ? -1 : 0))
                }

                i += 1
            }
        }
    }

    /// 逐行改写可见性修饰符、追踪词法深度，并按完整顶层声明边界分块。
    private static func rewriteAndSplit(_ lines: [String]) -> [[String]] {
        var state = ScanState()
        var chunks: [[String]] = []
        var current: [String] = []
        var hasSubstantial = false
        var lastCode: String? = nil
        var prevAtZero = false

        for index in lines.indices {
            let line = lines[index]
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            let startsInComment = state.blockComment > 0 || state.inMultiline
            let isComment = startsInComment || trimmed.hasPrefix("//") || trimmed.hasPrefix("/*") || trimmed.hasPrefix("*")

            if prevAtZero && hasSubstantial && !startsInComment,
                let prevCode = lastCode, !prevCode.hasPrefix("@") && !matches(contEndRegex, in: prevCode),
                let nextLine = nextNonCommentLine(in: lines, from: index), !matches(contStartRegex, in: nextLine)
            {
                chunks.append(current)
                current = []
                hasSubstantial = false
                lastCode = nil
            }

            let text = isComment ? line : rules.reduce(line) { current, rule in
                guard !rule.topOnly || state.brace == 0 else {
                    return current
                }

                let range = NSRange(current.startIndex ..< current.endIndex, in: current)
                return rule.regex.firstMatch(in: current, range: range) == nil
                    ? current
                    : rule.regex.stringByReplacingMatches(in: current, range: range, withTemplate: rule.template)
            }
            let textTrimmed = text.trimmingCharacters(in: .whitespaces)
            state.scan(text, trimmed: textTrimmed)
            current.append(text)

            if !textTrimmed.isEmpty && !isComment && !textTrimmed.hasPrefix("#") {
                lastCode = textTrimmed
                hasSubstantial = hasSubstantial || !matches(pureAttrRegex, in: textTrimmed)
            }

            prevAtZero = state.brace == 0 && state.paren == 0 && state.bracket == 0 && state.ifdef == 0
        }

        if !current.isEmpty { chunks.append(current) }

        return chunks
    }

    /// 将独立的 `Sendable` 协议扩展合并回其类型定义所在的分片块，满足 Swift 6 同文件一致性要求。
    private static func mergeSendableChunks(_ chunks: [[String]]) -> [[String]] {
        chunks.reduce(into: []) { merged, chunk in
            let code = chunk.map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty && !$0.hasPrefix("//") && !$0.hasPrefix("#") }

            if !code.isEmpty, code.allSatisfy({ matches(sendableExtRegex, in: $0) }), !merged.isEmpty {
                merged[merged.count - 1].append(contentsOf: chunk)
            } else {
                merged.append(chunk)
            }
        }
    }

    /// 向后查找下一条非空非注释代码行，用于判定顶层声明切分点是否为续行。
    private static func nextNonCommentLine(in lines: [String], from start: Int) -> String? {
        var inBlock = false

        for line in lines[start...] {
            let t = line.trimmingCharacters(in: .whitespaces)

            if inBlock || t.hasPrefix("/*") {
                inBlock = !t.contains("*/")
            } else if !t.isEmpty, !t.hasPrefix("//"), !t.hasPrefix("*") {
                return t
            }
        }

        return nil
    }

    /// 检查字符串是否命中指定正则表达式。
    private static func matches(_ regex: NSRegularExpression, in text: String) -> Bool {
        regex.firstMatch(in: text, range: NSRange(text.startIndex ..< text.endIndex, in: text)) != nil
    }

    /// 按总行数将顶层声明块均分为 16 个分片，不拆散单个顶层块。
    private static func distributeIntoShards(_ chunks: [[String]]) -> [[String]] {
        var shards: [[String]] = Array(repeating: [], count: 16)
        var chunkIndex = 0
        var remainingLines = chunks.reduce(0) { $0 + $1.count }

        for shardIndex in 0 ..< 16 {
            let remainingShards = 16 - shardIndex
            let targetLines = (remainingLines + remainingShards - 1) / remainingShards
            var shardLines = 0

            while chunkIndex < chunks.count {
                if shardIndex < 15, shardLines > 0, (chunks.count - chunkIndex <= remainingShards - 1 || shardLines >= targetLines) {
                    break
                }

                let chunk = chunks[chunkIndex]
                shards[shardIndex].append(contentsOf: chunk)
                shardLines += chunk.count
                remainingLines -= chunk.count
                chunkIndex += 1
            }
        }

        return shards
    }
}

// MARK: - ZlibCodec

/// 封装系统 `libz.1.dylib` 的无损 zlib 9 级压缩、解压与 CRC32 校验能力（底层均为无状态纯函数）。
private final class ZlibCodec: @unchecked Sendable {
    /// 打开的动态库句柄与函数指针。
    private let handle: UnsafeMutableRawPointer
    private let compress2Fn: @convention(c) (UnsafeMutablePointer<UInt8>, UnsafeMutablePointer<UInt>, UnsafePointer<UInt8>, UInt, Int32) -> Int32
    private let uncompressFn: @convention(c) (UnsafeMutablePointer<UInt8>, UnsafeMutablePointer<UInt>, UnsafePointer<UInt8>, UInt) -> Int32
    private let crc32Fn: @convention(c) (UInt, UnsafePointer<UInt8>?, UInt32) -> UInt

    /// 加载系统共享库并绑定压缩、解压与校验函数指针。
    init() throws {
        guard let handle = dlopen("/usr/lib/libz.1.dylib", RTLD_NOW) else {
            throw SlimError("无法加载 /usr/lib/libz.1.dylib")
        }

        guard let c = dlsym(handle, "compress2"), let u = dlsym(handle, "uncompress"), let r = dlsym(handle, "crc32") else {
            dlclose(handle)
            throw SlimError("无法解析 libz.1.dylib 符号")
        }

        self.handle = handle
        compress2Fn = unsafeBitCast(c, to: type(of: compress2Fn))
        uncompressFn = unsafeBitCast(u, to: type(of: uncompressFn))
        crc32Fn = unsafeBitCast(r, to: type(of: crc32Fn))
    }

    deinit {
        dlclose(handle)
    }

    /// 计算 `type + payload` 字节序列的 IEEE CRC32 校验值。
    func crc32(typeBytes: Data, payload: Data) -> UInt32 {
        let crc = [typeBytes, payload].reduce(crc32Fn(0, nil, 0)) { current, chunk in
            chunk.withUnsafeBytes { ptr in
                guard let base = ptr.bindMemory(to: UInt8.self).baseAddress else {
                    return current
                }

                return crc32Fn(current, base, UInt32(ptr.count))
            }
        }

        return UInt32(truncatingIfNeeded: crc)
    }

    /// 解压完整 zlib 流；按需倍增输出缓冲区直到完整解码。
    func uncompress(_ compressed: Data, initialCapacity: Int) throws -> Data {
        var capacity = Swift.max(initialCapacity, 65_536)

        while capacity <= 64 * 1024 * 1024 {
            let (status, output) = runBufferOp(input: compressed, capacity: capacity) { uncompressFn($0, &$1, $2, $3) }
            if status == 0 { return output }
            guard status == -5 else { throw SlimError("PNG zlib 解压失败，错误码 \(status)") }
            capacity *= 2
        }

        throw SlimError("PNG 解压数据超过 64 MiB 安全上限")
    }

    /// 使用最高压缩级别（9）重新压缩原始扫描行字节。
    func compressLevel9(_ raw: Data) throws -> Data {
        let (status, output) = runBufferOp(input: raw, capacity: raw.count + (raw.count / 100) + 128) { compress2Fn($0, &$1, $2, $3, 9) }

        guard status == 0 else {
            throw SlimError("PNG zlib 9 级压缩失败，错误码 \(status)")
        }

        return output
    }

    /// 统一分配输出缓冲区并安全绑定字节指针调用 zlib C 接口。
    private func runBufferOp(
        input: Data,
        capacity: Int,
        operation: (UnsafeMutablePointer<UInt8>, inout UInt, UnsafePointer<UInt8>, UInt) -> Int32
    ) -> (Int32, Data) {
        var output = Data(count: capacity)
        var destLen = UInt(capacity)

        let status = input.withUnsafeBytes { srcPtr in
            output.withUnsafeMutableBytes { dstPtr in
                guard let src = srcPtr.bindMemory(to: UInt8.self).baseAddress, let dst = dstPtr.bindMemory(to: UInt8.self).baseAddress else {
                    return Int32(-1)
                }

                return operation(dst, &destLen, src, UInt(input.count))
            }
        }

        if status == 0 {
            output.count = Int(destLen)
        }

        return (status, output)
    }
}

// MARK: - IconSlimmer

/// 裁剪 `.icns` 冗余分辨率块、无损重压缩内嵌 PNG，并用 `AppKit` 校验运行时加载与 1024 × 1024 位图规格。
private enum IconSlimmer {
    /// PNG 块元组别名：依次为类型字节、块名、负载与 CRC。
    private typealias PNGChunk = (type: Data, name: String, payload: Data, crc: Data)

    /// 8 组默认图标及不同角色允许保留的 `.icns` / PNG 块类型白名单。
    private static let defaultGroupIcons = Set(["Rise", "Front", "Hide", "Reveal", "Midnight", "Perch", "CherryPick", "Armful"].map { "AppIcon\($0).icns" })
    private static let defaultGroupChunkTypes: Set<String> = ["icp4", "ic04", "ic11", "ic12", "ic07", "ic13", "ic14", "ic09", "ic10", "info"]
    private static let runtimeVariantChunkTypes: Set<String> = ["ic10", "ic12"]
    private static let keptPNGChunkTypes: Set<String> = ["IHDR", "PLTE", "tRNS", "pHYs", "iCCP", "sRGB", "gAMA", "cHRM", "IDAT", "IEND"]
    private static let pngSignature = Data([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])
    private static let icnsMagic = Data("icns".utf8)

    /// 递归查找目标目录下所有 `AppIcon*.icns`（跳过 `.app` 壳包目录）。
    private static func findIconFiles(in directory: URL) throws -> [URL] {
        guard let enumerator = FileManager.default.enumerator(
            at: directory,
            includingPropertiesForKeys: [.isDirectoryKey, .isSymbolicLinkKey],
            options: [.skipsHiddenFiles]
        ) else {
            throw SlimError("无法遍历目录 “\(directory.path)”")
        }

        var icons: [URL] = []

        for case let url as URL in enumerator {
            let values = try url.resourceValues(forKeys: [.isDirectoryKey, .isSymbolicLinkKey])

            if values.isDirectory == true, values.isSymbolicLink != true, url.pathExtension == "app" {
                enumerator.skipDescendants()
            } else if values.isDirectory != true, values.isSymbolicLink != true, url.lastPathComponent.hasPrefix("AppIcon"), url.lastPathComponent.hasSuffix(".icns") {
                icons.append(url)
            }
        }

        return icons.sorted { $0.path < $1.path }
    }

    /// 精简目录下全部 `AppIcon*.icns` 并逐一做 `AppKit` 加载校验。
    static func processResources(at directory: URL) throws {
        let icons = try findIconFiles(in: directory)

        guard !icons.isEmpty else {
            throw SlimError("目录 “\(directory.path)” 下未找到 AppIcon*.icns")
        }

        let zlib = try ZlibCodec()
        let errorLock = NSLock()
        var firstError: Error? = nil

        DispatchQueue.concurrentPerform(iterations: icons.count) { index in
            do {
                try slimIcon(at: icons[index], zlib: zlib)
            } catch {
                errorLock.withLock { firstError = firstError ?? error }
            }
        }

        if let firstError { throw firstError }

        try icons.forEach { try validateIcon(at: $0) }
    }

    /// 解析单个 `.icns`、过滤冗余块、重压缩内嵌 PNG 并写回文件。
    private static func slimIcon(at url: URL, zlib: ZlibCodec) throws {
        let data = try Data(contentsOf: url)

        guard data.count >= 8, data.starts(with: icnsMagic), Int(data.readUInt32BE(at: 4)) == data.count else {
            throw SlimError("“\(url.lastPathComponent)” 不是有效的 icns 文件")
        }

        let allowedTypes = defaultGroupIcons.contains(url.lastPathComponent) ? defaultGroupChunkTypes : runtimeVariantChunkTypes
        var keptChunks: [(type: Data, payload: Data)] = []
        var cursor = 8

        while cursor < data.count {
            let chunkLength = cursor + 8 <= data.count ? Int(data.readUInt32BE(at: cursor + 4)) : -1

            guard chunkLength >= 8, cursor + chunkLength <= data.count else {
                throw SlimError("“\(url.lastPathComponent)” 块头截断或长度非法")
            }

            let typeData = Data(data[cursor ..< cursor + 4])
            let rawPayload = Data(data[cursor + 8 ..< cursor + chunkLength])
            cursor += chunkLength

            if allowedTypes.contains(String(decoding: typeData, as: UTF8.self)) {
                let payload = rawPayload.starts(with: pngSignature) ? try optimizePNG(rawPayload, zlib: zlib) : rawPayload
                keptChunks.append((typeData, payload))
            }
        }

        guard !keptChunks.isEmpty else {
            throw SlimError("“\(url.lastPathComponent)” 过滤后没有任何保留块")
        }

        var output = Data(icnsMagic)
        output.appendUInt32BE(UInt32(8 + keptChunks.reduce(0) { $0 + 8 + $1.payload.count }))

        for chunk in keptChunks {
            output.append(chunk.type)
            output.appendUInt32BE(UInt32(8 + chunk.payload.count))
            output.append(chunk.payload)
        }

        try output.write(to: url)
    }

    /// 对单个 PNG 剥离非色彩辅助块并用 zlib 9 级做逐比特无损重压缩（仅在体积更小时替换 `IDAT`）。
    private static func optimizePNG(_ data: Data, zlib: ZlibCodec) throws -> Data {
        let parsed = try parsePNGChunks(data)

        guard let ihdr = parsed.ihdr, !parsed.combinedIDAT.isEmpty else {
            return data
        }

        let rawScanlines = try zlib.uncompress(parsed.combinedIDAT, initialCapacity: estimateScanlineBytes(ihdr: ihdr))
        let recompressedIDAT = try zlib.compressLevel9(rawScanlines)

        guard try zlib.uncompress(recompressedIDAT, initialCapacity: rawScanlines.count) == rawScanlines else {
            throw SlimError("PNG 重压缩后解压字节与原始扫描行不一致")
        }

        let useNewIDAT = (recompressedIDAT.count + 12) < parsed.oldIDATBytes

        guard useNewIDAT || parsed.strippedAuxiliary else {
            return data
        }

        var output = Data(pngSignature)
        var wroteIDAT = false

        for chunk in parsed.chunks {
            if chunk.name == "IDAT", useNewIDAT {
                if !wroteIDAT {
                    wroteIDAT = true
                    let idatType = Data("IDAT".utf8)
                    output.appendUInt32BE(UInt32(recompressedIDAT.count))
                    output.append(idatType)
                    output.append(recompressedIDAT)
                    output.appendUInt32BE(zlib.crc32(typeBytes: idatType, payload: recompressedIDAT))
                }
            } else {
                output.appendUInt32BE(UInt32(chunk.payload.count))
                output.append(chunk.type)
                output.append(chunk.payload)
                output.append(chunk.crc)
            }
        }

        return output
    }

    /// 解析 PNG 数据块并聚合 `IDAT` 负载，同时剥离白名单之外的非色彩辅助块。
    private static func parsePNGChunks(_ data: Data) throws -> (chunks: [PNGChunk], ihdr: Data?, combinedIDAT: Data, oldIDATBytes: Int, strippedAuxiliary: Bool) {
        var cursor = 8
        var chunks: [PNGChunk] = []
        var ihdr: Data? = nil
        var combinedIDAT = Data()
        var oldIDATBytes = 0
        var strippedAuxiliary = false

        while cursor < data.count {
            let length = cursor + 12 <= data.count ? Int(data.readUInt32BE(at: cursor)) : -1
            let crcStart = cursor + 8 + length

            guard length >= 0, crcStart + 4 <= data.count else {
                throw SlimError("PNG 块头截断或负载越界")
            }

            let typeData = Data(data[cursor + 4 ..< cursor + 8])
            let name = String(decoding: typeData, as: UTF8.self)
            let payload = Data(data[cursor + 8 ..< crcStart])
            let crc = Data(data[crcStart ..< crcStart + 4])
            cursor = crcStart + 4

            guard keptPNGChunkTypes.contains(name) else {
                strippedAuxiliary = true
                continue
            }

            if name == "IHDR" {
                ihdr = payload
            } else if name == "IDAT" {
                combinedIDAT.append(payload)
                oldIDATBytes += 12 + payload.count
            }

            chunks.append((typeData, name, payload, crc))
        }

        return (chunks, ihdr, combinedIDAT, oldIDATBytes, strippedAuxiliary)
    }

    /// 根据 `IHDR` 头估算未压缩 PNG 扫描行字节数，减少解压缓冲区扩容次数。
    private static func estimateScanlineBytes(ihdr: Data) -> Int {
        guard ihdr.count >= 13 else {
            return 65_536
        }

        let width = Int(ihdr.readUInt32BE(at: 0))
        let height = Int(ihdr.readUInt32BE(at: 4))
        let channels = [0: 1, 3: 1, 2: 3, 4: 2][ihdr[9]] ?? 4

        return Swift.max(height * (1 + (width * channels * Int(ihdr[8]) + 7) / 8), 65_536)
    }

    /// 使用 `AppKit` 加载精简后的 `.icns`，断言逻辑尺寸为 `512 × 512` 且能取到 `1024 × 1024` 位图。
    private static func validateIcon(at url: URL) throws {
        guard let image = NSImage(contentsOf: url) else {
            throw SlimError("AppKit 无法加载精简后的图标 “\(url.lastPathComponent)”")
        }

        guard image.size == NSSize(width: 512, height: 512) else {
            throw SlimError("图标 “\(url.lastPathComponent)” 的逻辑尺寸应为 512×512，实际为 \(image.size)")
        }

        var proposedRect = CGRect(x: 0, y: 0, width: 1024, height: 1024)
        let cgImage = image.cgImage(forProposedRect: &proposedRect, context: nil, hints: nil)

        guard let cgImage, cgImage.width == 1024, cgImage.height == 1024 else {
            throw SlimError("图标 “\(url.lastPathComponent)” 无法渲染为 1024×1024 位图")
        }
    }
}
