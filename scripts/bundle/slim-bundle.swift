// 打包瘦身辅助工具：在构建与打包阶段清理静态库冗余保活标记、收敛 UniFFI 绑定派发方式并无损精简 `.icns` 图标资源。
//
// 用法：
//   swift scripts/bundle/slim-bundle.swift allow-dead-strip <libspooky_ffi.a 路径>
//   swift scripts/bundle/slim-bundle.swift finalize-bindings <spooky_ffi.swift 路径>
//   swift scripts/bundle/slim-bundle.swift slim-icons <Contents/Resources 目录路径>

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

/// 根据子命令分发到静态库剥离、绑定收敛或图标精简入口。
func runCLI() {
    guard CommandLine.arguments.count == 3 else {
        fail("用法：slim-bundle.swift <allow-dead-strip|finalize-bindings|slim-icons> <目标路径>")
    }

    do {
        switch CommandLine.arguments[1] {
        case "allow-dead-strip":
            try DeadStripProcessor.processArchive(at: URL(fileURLWithPath: CommandLine.arguments[2]))

        case "finalize-bindings":
            try BindingsFinalizer.processFile(at: URL(fileURLWithPath: CommandLine.arguments[2]))

        case "slim-icons":
            try IconSlimmer.processResources(at: URL(fileURLWithPath: CommandLine.arguments[2], isDirectory: true))

        default:
            fail("不支持的子命令 “\(CommandLine.arguments[1])”")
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
        for index in 0 ..< 4 {
            self[offset + index] = UInt8(truncatingIfNeeded: value >> (index * 8))
        }
    }

    /// 从指定偏移读取大端 `UInt32`。
    func readUInt32BE(at offset: Int) -> UInt32 {
        (0 ..< 4).reduce(0) { ($0 << 8) | UInt32(self[offset + $1]) }
    }

    /// 向末尾追加大端 `UInt32`。
    mutating func appendUInt32BE(_ value: UInt32) {
        for shift in stride(from: 24, through: 0, by: -8) {
            append(UInt8(truncatingIfNeeded: value >> shift))
        }
    }

    /// 从指定偏移读取以 `\0` 截断的 ASCII 字符串，最长不超过 `maxLength` 字节。
    func readCString(at offset: Int, maxLength: Int) -> String {
        let limit = Swift.min(offset + maxLength, count)
        var end = offset

        while end < limit, self[end] != 0 {
            end += 1
        }

        return String(decoding: self[offset ..< end], as: UTF8.self)
    }
}

// MARK: - DeadStripProcessor

/// 清除 Mach-O 静态库中 FFI 符号与普通节的不可剥离标记，使链接器 `-dead_strip` 能剔除未调用的 Rust 模块。
private enum DeadStripProcessor {
    /// BSD `ar` 归档魔数、Mach-O 魔数及加载命令和保活位常量。
    private static let archiveMagic = Data("!<arch>\n".utf8)
    private static let machOMagic64: UInt32 = 0xfeed_facf
    private static let loadCommandSymtab: UInt32 = 0x2
    private static let loadCommandSegment64: UInt32 = 0x19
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
            let sizeText = String(decoding: data[cursor + 48 ..< cursor + 58], as: UTF8.self)
                .trimmingCharacters(in: .whitespaces)

            guard let memberSize = Int(sizeText), memberSize >= 0, cursor + 60 + memberSize <= data.count else {
                throw SlimError("归档成员大小在偏移 \(cursor) 处无效")
            }

            let memberStart = cursor + 60
            let memberEnd = memberStart + memberSize
            var payloadStart = memberStart

            if arName.hasPrefix("#1/") {
                let lenText = String(arName.dropFirst(3)).trimmingCharacters(in: .whitespaces)

                guard let nameLength = Int(lenText), nameLength >= 0, nameLength <= memberSize else {
                    throw SlimError("无效的扩展成员文件名长度 “\(arName)”")
                }

                payloadStart += nameLength
            }

            if memberEnd - payloadStart >= 32, data.readUInt32LE(at: payloadStart) == machOMagic64 {
                modified = try clearObjectFlags(in: &data, objectStart: payloadStart, objectEnd: memberEnd) || modified
            }

            // BSD `ar` 按 2 字节偶对齐填充奇数长度的成员。
            cursor = memberEnd + (memberSize % 2)
        }

        if modified {
            try data.write(to: url)
        }
    }

    /// 遍历单个 64 位 Mach-O 目标文件的加载命令，分别清理普通节属性与目标 FFI 符号标记。
    private static func clearObjectFlags(in data: inout Data, objectStart: Int, objectEnd: Int) throws -> Bool {
        let commandCount = Int(data.readUInt32LE(at: objectStart + 16))
        let commandsEnd = objectStart + 32 + Int(data.readUInt32LE(at: objectStart + 20))

        guard commandsEnd <= objectEnd else {
            throw SlimError("Mach-O 加载命令超出目标成员范围")
        }

        var offset = objectStart + 32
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

            if command == loadCommandSegment64 {
                modified = try clearSegmentSections(in: &data, offset: offset, size: size) || modified
            } else if command == loadCommandSymtab {
                modified = try clearSymtabSymbols(
                    in: &data,
                    objectStart: objectStart,
                    objectEnd: objectEnd,
                    offset: offset,
                    size: size
                ) || modified
            }

            offset += size
        }

        return modified
    }

    /// 清除 `LC_SEGMENT_64` 中普通代码、常量与字面量节上的 `S_ATTR_NO_DEAD_STRIP`。
    private static func clearSegmentSections(in data: inout Data, offset: Int, size: Int) throws -> Bool {
        guard size >= 72 else {
            throw SlimError("LC_SEGMENT_64 长度不足")
        }

        let sectionCount = Int(data.readUInt32LE(at: offset + 64))

        guard 72 + sectionCount * 80 <= size else {
            throw SlimError("LC_SEGMENT_64 节头越界")
        }

        let preservedPrefixes = ["__mod_", "__objc_", "__swift", "__eh_frame", "__compact_unwind", "__thread_"]
        var modified = false

        for index in 0 ..< sectionCount {
            let sectOffset = offset + 72 + index * 80
            let sectname = data.readCString(at: sectOffset, maxLength: 16)
            let segname = data.readCString(at: sectOffset + 16, maxLength: 16)
            let flags = data.readUInt32LE(at: sectOffset + 64)

            guard
                (flags & sectionNoDeadStrip) != 0,
                strippableSectionTypes.contains(flags & 0xff),
                segname == "__TEXT" || segname == "__DATA" || segname == "__DATA_CONST",
                !preservedPrefixes.contains(where: { sectname.hasPrefix($0) })
            else {
                continue
            }

            data.writeUInt32LE(flags & ~sectionNoDeadStrip, at: sectOffset + 64)
            modified = true
        }

        return modified
    }

    /// 遍历 `LC_SYMTAB`，清除已定义外部 UniFFI 导出符号的 `N_NO_DEAD_STRIP` 位。
    private static func clearSymtabSymbols(
        in data: inout Data,
        objectStart: Int,
        objectEnd: Int,
        offset: Int,
        size: Int
    ) throws -> Bool {
        guard size >= 24 else {
            throw SlimError("LC_SYMTAB 长度不足")
        }

        let symStart = objectStart + Int(data.readUInt32LE(at: offset + 8))
        let nsyms = Int(data.readUInt32LE(at: offset + 12))
        let strStart = objectStart + Int(data.readUInt32LE(at: offset + 16))
        let strsize = Int(data.readUInt32LE(at: offset + 20))
        let strEnd = strStart + strsize

        guard symStart + nsyms * 16 <= objectEnd, strEnd <= objectEnd else {
            throw SlimError("符号表或字符串表超出目标成员范围")
        }

        var modified = false

        for index in 0 ..< nsyms {
            let entry = symStart + index * 16
            let symbolType = data[entry + 4]

            // 仅处理非调试的已定义外部符号：`N_STAB == 0`、`N_TYPE == N_SECT (0x0e)`、`N_EXT == 0x01`。
            guard (symbolType & 0xe0) == 0, (symbolType & 0x0e) == 0x0e, (symbolType & 0x01) != 0 else {
                continue
            }

            let desc = data.readUInt16LE(at: entry + 6)
            let stringIndex = Int(data.readUInt32LE(at: entry))

            guard (desc & symbolNoDeadStrip) != 0, stringIndex < strsize else {
                continue
            }

            let name = data.readCString(at: strStart + stringIndex, maxLength: strEnd - (strStart + stringIndex))

            guard name.hasPrefix("_uniffi_") || name.hasPrefix("_ffi_spooky_ffi_") else {
                continue
            }

            data.writeUInt16LE(desc & ~symbolNoDeadStrip, at: entry + 6)
            modified = true
        }

        return modified
    }
}

// MARK: - BindingsFinalizer

/// 将 UniFFI 生成的绑定收敛为 `package` 可见性，消除冗余协议、VTable 与 `[no dead strip]` 对 `-dead_strip` 的阻碍。
private enum BindingsFinalizer {
    /// 匹配纯 Rust 对象包装类声明（协议名严格等于 `<类名>Protocol`，不匹配 `Ffi*Impl: Ffi*` 回调包装类）。
    private static let objectClassRegex = try! NSRegularExpression(
        pattern: "^open class (Ffi[A-Za-z0-9_]+): \\1Protocol, @unchecked Sendable \\{$"
    )

    /// 匹配 `with_foreign` 回调包装类声明，保留其对回调协议的一致性但移除 `open` 继承。
    private static let callbackClassRegex = try! NSRegularExpression(
        pattern: "^open class (Ffi[A-Za-z0-9_]+Impl): (Ffi[A-Za-z0-9_]+), @unchecked Sendable \\{$"
    )

    /// 匹配行首的 `open func ` 声明并保留原有前导缩进。
    private static let openFuncRegex = try! NSRegularExpression(pattern: "^([ \\t]*)open func ")

    /// 匹配代码中的 `public` 声明修饰符（跳过反引号标识符如 `` `public` ``）。
    private static let publicModifierRegex = try! NSRegularExpression(
        pattern: "(?<!`)\\bpublic\\s+(?=(?:final\\s+class|class|struct|enum|indirect\\s+enum|actor|protocol|static\\s+(?:func|var|let)|convenience\\s+init|func|var|let|init|typealias|extension)\\b)"
    )

    /// 匹配单独占一行的 `public` 修饰符（例如 UniFFI 错误枚举声明前的换行写法）。
    private static let standalonePublicRegex = try! NSRegularExpression(pattern: "^([ \\t]*)public([ \\t]*)$")

    /// 按行改写生成的 Swift 绑定文件，仅在内容变化时写回磁盘。
    static func processFile(at url: URL) throws {
        let source = try String(contentsOf: url, encoding: .utf8)
        let lines = source.components(separatedBy: "\n")
        var updatedLines: [String] = []
        updatedLines.reserveCapacity(lines.count)
        var modified = false

        for line in lines {
            let trimmed = line.trimmingCharacters(in: .whitespaces)

            // 跳过注释行，避免改动文档注释中的英文单词 `public`。
            if trimmed.hasPrefix("//") || trimmed.hasPrefix("/*") || trimmed.hasPrefix("*") {
                updatedLines.append(line)
                continue
            }

            let rewritten = rewriteCodeLine(line)

            if rewritten != line {
                modified = true
            }

            updatedLines.append(rewritten)
        }

        guard modified else {
            return
        }

        try updatedLines.joined(separator: "\n").write(to: url, atomically: true, encoding: .utf8)
    }

    /// 改写单行代码中的 `open` 与 `public` 声明修饰符。
    private static func rewriteCodeLine(_ line: String) -> String {
        var result = line

        for (regex, template) in [
            (objectClassRegex, "package final class $1: @unchecked Sendable {"),
            (callbackClassRegex, "package final class $1: $2, @unchecked Sendable {"),
            (openFuncRegex, "$1package func "),
            (publicModifierRegex, "package "),
            (standalonePublicRegex, "$1package$2"),
        ] {
            let range = NSRange(result.startIndex ..< result.endIndex, in: result)

            if regex.firstMatch(in: result, range: range) != nil {
                result = regex.stringByReplacingMatches(in: result, range: range, withTemplate: template)
            }
        }

        return result
    }
}

// MARK: - ZlibCodec

/// 封装系统 `libz.1.dylib` 的无损 zlib 9 级压缩、解压与 CRC32 校验能力。
private final class ZlibCodec {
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
        var crc = crc32Fn(0, nil, 0)

        for chunk in [typeBytes, payload] {
            chunk.withUnsafeBytes { ptr in
                if let base = ptr.bindMemory(to: UInt8.self).baseAddress {
                    crc = crc32Fn(crc, base, UInt32(ptr.count))
                }
            }
        }

        return UInt32(truncatingIfNeeded: crc)
    }

    /// 解压完整 zlib 流；按需倍增输出缓冲区直到完整解码。
    func uncompress(_ compressed: Data, initialCapacity: Int) throws -> Data {
        var capacity = Swift.max(initialCapacity, 65_536)

        while capacity <= 64 * 1024 * 1024 {
            let (status, output) = runBufferOp(input: compressed, capacity: capacity) {
                uncompressFn($0, &$1, $2, $3)
            }

            if status == 0 {
                return output
            }

            guard status == -5 else {
                throw SlimError("PNG zlib 解压失败，错误码 \(status)")
            }

            capacity *= 2
        }

        throw SlimError("PNG 解压数据超过 64 MiB 安全上限")
    }

    /// 使用最高压缩级别（9）重新压缩原始扫描行字节。
    func compressLevel9(_ raw: Data) throws -> Data {
        let (status, output) = runBufferOp(input: raw, capacity: raw.count + (raw.count / 100) + 128) {
            compress2Fn($0, &$1, $2, $3, 9)
        }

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
                guard
                    let src = srcPtr.bindMemory(to: UInt8.self).baseAddress,
                    let dst = dstPtr.bindMemory(to: UInt8.self).baseAddress
                else {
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
    private static let defaultGroupIcons: Set<String> = [
        "AppIconRise.icns", "AppIconFront.icns", "AppIconHide.icns", "AppIconReveal.icns",
        "AppIconMidnight.icns", "AppIconPerch.icns", "AppIconCherryPick.icns", "AppIconArmful.icns",
    ]
    private static let defaultGroupChunkTypes: Set<String> = ["icp4", "ic04", "ic11", "ic12", "ic07", "ic13", "ic14", "ic09", "ic10", "info"]
    private static let runtimeVariantChunkTypes: Set<String> = ["ic10", "ic12"]
    private static let keptPNGChunkTypes: Set<String> = ["IHDR", "PLTE", "tRNS", "pHYs", "iCCP", "sRGB", "gAMA", "cHRM", "IDAT", "IEND"]
    private static let pngSignature = Data([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a])
    private static let icnsMagic = Data("icns".utf8)

    /// 精简目录下全部 `AppIcon*.icns` 并逐一做 `AppKit` 加载校验。
    static func processResources(at directory: URL) throws {
        let entries = try FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil)
        let icons = entries
            .filter { $0.lastPathComponent.hasPrefix("AppIcon") && $0.lastPathComponent.hasSuffix(".icns") }
            .sorted { $0.lastPathComponent < $1.lastPathComponent }

        guard !icons.isEmpty else {
            throw SlimError("目录 “\(directory.path)” 下未找到 AppIcon*.icns")
        }

        let zlib = try ZlibCodec()

        for iconURL in icons {
            try slimIcon(at: iconURL, zlib: zlib)
            try validateIcon(at: iconURL)
        }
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
            guard cursor + 8 <= data.count else {
                throw SlimError("“\(url.lastPathComponent)” 块头截断")
            }

            let typeData = Data(data[cursor ..< cursor + 4])
            let chunkLength = Int(data.readUInt32BE(at: cursor + 4))

            guard chunkLength >= 8, cursor + chunkLength <= data.count else {
                throw SlimError("“\(url.lastPathComponent)” 块长度非法")
            }

            let rawPayload = Data(data[cursor + 8 ..< cursor + chunkLength])
            cursor += chunkLength

            guard allowedTypes.contains(String(decoding: typeData, as: UTF8.self)) else {
                continue
            }

            let payload = rawPayload.starts(with: pngSignature) ? try optimizePNG(rawPayload, zlib: zlib) : rawPayload
            keptChunks.append((typeData, payload))
        }

        guard !keptChunks.isEmpty else {
            throw SlimError("“\(url.lastPathComponent)” 过滤后没有任何保留块")
        }

        let bodySize = keptChunks.reduce(0) { $0 + 8 + $1.payload.count }
        var output = Data(icnsMagic)
        output.appendUInt32BE(UInt32(8 + bodySize))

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

                continue
            }

            output.appendUInt32BE(UInt32(chunk.payload.count))
            output.append(chunk.type)
            output.append(chunk.payload)
            output.append(chunk.crc)
        }

        return output
    }

    /// 解析 PNG 数据块并聚合 `IDAT` 负载，同时剥离白名单之外的非色彩辅助块。
    private static func parsePNGChunks(
        _ data: Data
    ) throws -> (chunks: [PNGChunk], ihdr: Data?, combinedIDAT: Data, oldIDATBytes: Int, strippedAuxiliary: Bool) {
        var cursor = 8
        var chunks: [PNGChunk] = []
        var ihdr: Data? = nil
        var combinedIDAT = Data()
        var oldIDATBytes = 0
        var strippedAuxiliary = false

        while cursor < data.count {
            guard cursor + 12 <= data.count else {
                throw SlimError("PNG 块头截断")
            }

            let length = Int(data.readUInt32BE(at: cursor))
            let typeData = Data(data[cursor + 4 ..< cursor + 8])
            let name = String(decoding: typeData, as: UTF8.self)
            let crcStart = cursor + 8 + length

            guard crcStart + 4 <= data.count else {
                throw SlimError("PNG 块负载越界")
            }

            let payload = Data(data[cursor + 8 ..< crcStart])
            let crc = Data(data[crcStart ..< crcStart + 4])
            cursor = crcStart + 4

            if !keptPNGChunkTypes.contains(name) {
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

        let channels = switch ihdr[9] {
        case 0, 3: 1
        case 2: 3
        case 4: 2
        default: 4
        }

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

        guard
            let cgImage = image.cgImage(forProposedRect: &proposedRect, context: nil, hints: nil),
            cgImage.width == 1024,
            cgImage.height == 1024
        else {
            throw SlimError("图标 “\(url.lastPathComponent)” 无法渲染为 1024×1024 位图")
        }
    }
}
