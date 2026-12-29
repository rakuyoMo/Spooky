// 合成这一版的更新清单：把每种语言的更新说明嵌进 generate_appcast 生成的条目，
// 再从上一份清单带上比这一版更稳定的各通道里最新的条目
//
// 由 scripts/release/appcast.sh 调用；改写会让清单原有的签名失效，之后须用 sign_update 重签
// 用法：
//   swift scripts/release/compose-appcast.swift <appcast.xml> <说明目录> [<上一份更新清单>]
//   swift scripts/release/compose-appcast.swift --validate-previous-feed <arm64|x86_64> <上一份更新清单>

import Foundation

/// Sparkle 的 XML 命名空间，`sparkle:` 前缀的元素属于它
let sparkleNamespace = "http://www.andymatuschak.org/xml-namespaces/sparkle"

/// App 支持的语言，按写进清单的顺序排列
///
/// 语言代码与 `Sources/Spooky/Resources/` 下的 `.lproj` 同名，既是说明的文件名，也是元素的 `xml:lang`：
/// Sparkle 在同名元素里按用户的语言偏好挑出一个
let languages = ["en", "zh-Hans", "zh-Hant", "ja", "ko", "de", "fr", "es"]

/// 通道从最稳定到最不稳定的顺序，稳定版的条目不带 `sparkle:channel`
///
/// 后面的通道接收前面所有通道的条目，所以较新的条目会让同一通道及其后各通道里较旧的条目失去作用
let channels: [String?] = [nil, "beta", "development"]

/// 更新清单对应的目标 CPU 架构。
enum TargetArchitecture: String {
    case arm64
    case x86_64
}

/// 语义化版本号模式：`X.Y.Z`、公测版 `X.Y.Z-beta.N` 或内测版 `X.Y.Z-alpha.N`。
let versionPattern = #"(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-(alpha|beta)\.([1-9][0-9]*))?"#

/// Apple Silicon 安装包文件名模式：匹配 `Spooky-<版本>-arm64.zip` 或历史 `Spooky-<版本>.zip`。
let arm64ArchiveRegex = try! NSRegularExpression(
    pattern: #"^Spooky-\#(versionPattern)(-arm64)?\.zip$"#
)

/// Intel 安装包文件名模式：严格匹配 `Spooky-<版本>-x86_64.zip`。
let x86_64ArchiveRegex = try! NSRegularExpression(
    pattern: #"^Spooky-\#(versionPattern)-x86_64\.zip$"#
)

/// 命令行用法说明。
let usageMessage =
    "用法：swift scripts/release/compose-appcast.swift <appcast.xml> <说明目录> [<上一份更新清单>] "
    + "或 --validate-previous-feed <arm64|x86_64> <上一份更新清单>"

// 支持独立预检模式与合成模式两种入口。
let arguments = CommandLine.arguments

if arguments.count >= 2 && arguments[1] == "--validate-previous-feed" {
    guard arguments.count == 4 else {
        fail(usageMessage)
    }

    guard let targetArch = TargetArchitecture(rawValue: arguments[2]) else {
        fail("不支持的目标架构 “\(arguments[2])”，请使用 arm64 或 x86_64")
    }

    let previousFeedPath = arguments[3]
    let previousFeed = readDocument(at: previousFeedPath)
    validatePreviousFeed(previousFeed, for: targetArch, path: previousFeedPath)
} else {
    guard arguments.count == 3 || arguments.count == 4 else {
        fail(usageMessage)
    }

    composeAppcast(
        appcastPath: arguments[1],
        notesDirectory: arguments[2],
        previousFeedPath: arguments.count == 4 ? arguments[3] : nil
    )
}

// MARK: - Composing

/// 嵌入说明、带上更稳定通道的条目，校验后写回原文件
func composeAppcast(appcastPath: String, notesDirectory: String, previousFeedPath: String?) {
    // 1. 先读入全部说明，缺一份就在改动清单之前退出
    let notes = languages.map { readNotes(at: "\(notesDirectory)/\($0).md") }

    // 2. 读入 generate_appcast 生成的清单，经共享结构与条目门禁校验并取出唯一条目
    let document = readDocument(at: appcastPath)
    let validated = validatedChannels(in: document, requireSingleChannel: true, feedLabel: appcastPath)

    guard
        let channelEntry = validated.first,
        channelEntry.items.count == 1,
        let item = channelEntry.items.first
    else {
        fail("\(appcastPath) 须恰好包含一个 <item>")
    }

    let channel = channelEntry.channel
    let enclosures = unnamespacedEnclosures(in: item, feedLabel: appcastPath)

    guard enclosures.count == 1, let enclosure = enclosures.first else {
        fail("\(appcastPath) 的 <item> 须恰好包含一个 <enclosure>")
    }

    // generate_appcast 遇到私钥与 App 里的公钥不配对时只给出警告、不签安装包，这样的条目 App 不会安装
    guard
        let signature = enclosure.attribute(forLocalName: "edSignature", uri: sparkleNamespace)?
            .stringValue?
            .trimmingCharacters(in: .whitespacesAndNewlines),
        !signature.isEmpty
    else {
        fail("安装包没有 EdDSA 签名：私钥与 App 的 SUPublicEDKey 不配对")
    }

    let targetArch = targetArchitecture(of: enclosure)

    let (newRank, _) = validateItem(
        item,
        for: targetArch,
        feedLabel: "\(targetArch.rawValue) 的更新清单 “\(appcastPath)”"
    )

    // 3. 每种语言一份说明，`en` 在前
    for (language, content) in zip(languages, notes) {
        item.addChild(descriptionElement(language: language, content: content))
    }

    // 4. 公测版与内测版的清单带上更稳定的各通道里最新的条目，选了这些通道的用户仍能收到它们
    if let previousFeedPath {
        let previousFeed = readDocument(at: previousFeedPath)
        let validatedPreviousItems = validatePreviousFeed(
            previousFeed,
            for: targetArch,
            path: previousFeedPath
        )

        let previousItems = carriedItems(from: validatedPreviousItems, below: newRank)

        for previousItem in previousItems {
            channel.addChild(previousItem)
        }
    }

    // 5. 按缩进格式序列化，确认解析结果与读入的说明一致后再落盘
    let data = document.xmlData(options: .nodePrettyPrint)

    verifyDescriptions(in: data, expected: notes)

    do {
        try data.write(to: URL(fileURLWithPath: appcastPath), options: .atomic)
    } catch {
        fail("写入 \(appcastPath) 失败：\(error.localizedDescription)")
    }
}

/// 上一份清单里比这一版更稳定的每个通道各取构建号最大的一个条目，复制一份
///
/// 同一通道与更不稳定的通道里的条目都比这一版旧，选了这些通道的用户会收到这一版，不再带上
func carriedItems(from previousItems: [XMLElement], below newRank: Int) -> [XMLElement] {
    (0 ..< newRank).compactMap { channelRank in
        let newest = previousItems
            .filter { rank(of: $0) == channelRank }
            .max { buildNumber(of: $0) < buildNumber(of: $1) }

        return newest?.copy() as? XMLElement
    }
}

// MARK: - Helpers

/// 从 `<enclosure url="...">` 提取未解码的下载路径末尾文件名；路径缺失、指向目录或含百分号转义时返回 `nil`。
func enclosureFileName(of enclosure: XMLElement) -> String? {
    guard
        let rawURL = enclosure.attribute(forName: "url")?.stringValue?
            .trimmingCharacters(in: .whitespacesAndNewlines),
        !rawURL.isEmpty,
        let encodedPath = URLComponents(string: rawURL)?.percentEncodedPath,
        !encodedPath.isEmpty,
        !encodedPath.hasSuffix("/")
    else {
        return nil
    }

    guard
        let fileName = encodedPath.split(separator: "/").last,
        !fileName.isEmpty,
        !fileName.contains("%")
    else {
        return nil
    }

    return String(fileName)
}

/// 校验安装包文件名是否符合指定目标架构的规范命名。
func matchesArchiveName(_ fileName: String, for targetArch: TargetArchitecture) -> Bool {
    let range = NSRange(fileName.startIndex..., in: fileName)

    switch targetArch {
    case .arm64:
        return arm64ArchiveRegex.firstMatch(in: fileName, range: range) != nil

    case .x86_64:
        return x86_64ArchiveRegex.firstMatch(in: fileName, range: range) != nil
    }
}

/// 根据新条目的安装包文件名推断目标架构；缺失有效文件名或不符合命名规则时直接报错退出。
func targetArchitecture(of enclosure: XMLElement) -> TargetArchitecture {
    let fileName = enclosureFileName(of: enclosure)

    if let fileName {
        if matchesArchiveName(fileName, for: .arm64) {
            return .arm64
        }

        if matchesArchiveName(fileName, for: .x86_64) {
            return .x86_64
        }
    }

    fail("安装包文件名 “\(fileName ?? "<空>")” 不符合架构命名规则")
}

/// 校验清单的 `/rss/channel/item` 结构，返回每个无命名空间 `<channel>` 及其非空无命名空间 `<item>` 列表。
func validatedChannels(
    in document: XMLDocument,
    requireSingleChannel: Bool,
    feedLabel: String
) -> [(channel: XMLElement, items: [XMLElement])] {
    guard
        let root = document.rootElement(),
        root.name == "rss",
        (root.uri ?? "").isEmpty
    else {
        fail("\(feedLabel) 缺少有效的 /rss/channel 结构")
    }

    let rootChildElements = (root.children ?? []).compactMap { $0 as? XMLElement }
    let channelElements = rootChildElements.filter {
        $0.name == "channel" && ($0.uri ?? "").isEmpty
    }

    guard !channelElements.isEmpty, channelElements.count == rootChildElements.count else {
        fail("\(feedLabel) 缺少有效的 /rss/channel 结构")
    }

    if requireSingleChannel, channelElements.count != 1 {
        fail("\(feedLabel) 须恰好包含一个 <channel>")
    }

    return channelElements.map { channel in
        let itemCandidates = (channel.children ?? [])
            .compactMap { $0 as? XMLElement }
            .filter { $0.localName == "item" || $0.name == "item" }

        let items = itemCandidates.filter {
            $0.name == "item" && ($0.uri ?? "").isEmpty
        }

        guard items.count == itemCandidates.count else {
            fail("\(feedLabel) 包含带命名空间的 <item>")
        }

        guard !items.isEmpty else {
            if requireSingleChannel {
                fail("\(feedLabel) 须恰好包含一个 <item>")
            }

            fail("\(feedLabel) 包含缺少 <item> 的 <channel>")
        }

        return (channel: channel, items: items)
    }
}

/// 按共享 XML 结构与条目门禁校验上一份清单是否与目标架构兼容，并返回全部已校验的 `<item>`。
@discardableResult
func validatePreviousFeed(
    _ previousFeed: XMLDocument,
    for targetArch: TargetArchitecture,
    path: String
) -> [XMLElement] {
    let feedLabel = "\(targetArch.rawValue) 的上一份更新清单 “\(path)”"
    let channelEntries = validatedChannels(
        in: previousFeed,
        requireSingleChannel: false,
        feedLabel: feedLabel
    )
    let items = channelEntries.flatMap(\.items)

    for item in items {
        validateItem(item, for: targetArch, feedLabel: feedLabel)
    }

    return items
}

/// 按统一规则校验单个 `<item>` 的 `<enclosure>`、`<sparkle:hardwareRequirements>`、通道与构建号。
@discardableResult
func validateItem(
    _ item: XMLElement,
    for targetArch: TargetArchitecture,
    feedLabel: String
) -> (rank: Int, build: Int) {
    validateEnclosures(in: item, for: targetArch, feedLabel: feedLabel)
    validateHardwareRequirements(in: item, for: targetArch, feedLabel: feedLabel)

    return (rank: rank(of: item), build: buildNumber(of: item))
}

/// 提取单个 `<item>` 中全部无命名空间 `<enclosure>`；若混入带命名空间的同类标签则报错退出。
func unnamespacedEnclosures(in item: XMLElement, feedLabel: String) -> [XMLElement] {
    let candidates = (item.children ?? [])
        .compactMap { $0 as? XMLElement }
        .filter { $0.localName == "enclosure" || $0.name == "enclosure" }

    let enclosures = candidates.filter {
        $0.name == "enclosure" && ($0.uri ?? "").isEmpty
    }

    guard enclosures.count == candidates.count else {
        fail("\(feedLabel) 包含带命名空间的 enclosure")
    }

    return enclosures
}

/// 校验单个 `<item>` 的全部 `<enclosure>` 下载文件名是否严格符合目标架构。
func validateEnclosures(in item: XMLElement, for targetArch: TargetArchitecture, feedLabel: String) {
    let enclosures = unnamespacedEnclosures(in: item, feedLabel: feedLabel)

    guard !enclosures.isEmpty else {
        fail("\(feedLabel) 包含缺少 enclosure 的条目")
    }

    for enclosure in enclosures {
        guard let fileName = enclosureFileName(of: enclosure) else {
            fail("\(feedLabel) 包含缺少有效下载文件名的 enclosure")
        }

        guard matchesArchiveName(fileName, for: targetArch) else {
            fail("\(feedLabel) 包含非 \(targetArch.rawValue) 产物 “\(fileName)”")
        }
    }
}

/// 按目标架构对称校验单个 `<item>` 中的 `<sparkle:hardwareRequirements>` 元素。
func validateHardwareRequirements(in item: XMLElement, for targetArch: TargetArchitecture, feedLabel: String) {
    let hardwareElements = item.elements(forLocalName: "hardwareRequirements", uri: sparkleNamespace)

    for hardwareElement in hardwareElements {
        let rawRequirement = (hardwareElement.stringValue ?? "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let displayRequirement = rawRequirement.isEmpty ? "<空>" : rawRequirement

        switch targetArch {
        case .x86_64:
            fail("\(feedLabel) 不得包含硬件要求 “\(displayRequirement)”")

        case .arm64:
            let hasElementChild = (hardwareElement.children ?? []).contains { $0.kind == .element }
            let segments = rawRequirement.split(separator: ",", omittingEmptySubsequences: false)
            let hasInvalidSegment = segments.contains { segment in
                let trimmed = segment.trimmingCharacters(in: .whitespacesAndNewlines)

                guard !trimmed.isEmpty else {
                    return true
                }

                let tokens = trimmed.split(whereSeparator: \.isWhitespace)
                return tokens.isEmpty || tokens.contains { $0 != "arm64" }
            }

            if hasElementChild || hasInvalidSegment {
                fail("\(feedLabel) 包含非 arm64 硬件要求 “\(displayRequirement)”")
            }
        }
    }
}

/// 条目所在通道在 `channels` 里的位置；遇到不认识的通道报错退出
func rank(of item: XMLElement) -> Int {
    let channelElements = item.elements(forLocalName: "channel", uri: sparkleNamespace)

    guard channelElements.count <= 1 else {
        fail("条目最多只能包含一个 sparkle:channel")
    }

    if let channelElement = channelElements.first {
        let hasElementChild = (channelElement.children ?? []).contains { $0.kind == .element }

        if hasElementChild {
            fail("条目的 sparkle:channel 不得包含子元素")
        }
    }

    let channel = channelElements.first?.stringValue

    guard let rank = channels.firstIndex(of: channel) else {
        fail("条目的通道 “\(channel ?? "")” 不是 beta 或 development")
    }

    return rank
}

/// 条目的构建号，即 `sparkle:version`
func buildNumber(of item: XMLElement) -> Int {
    let versionElements = item.elements(forLocalName: "version", uri: sparkleNamespace)

    guard versionElements.count <= 1 else {
        fail("条目只能包含一个 sparkle:version")
    }

    if let versionElement = versionElements.first {
        let hasElementChild = (versionElement.children ?? []).contains { $0.kind == .element }

        if hasElementChild {
            fail("条目的 sparkle:version 不得包含子元素")
        }
    }

    let version = versionElements.first?.stringValue

    guard let build = version.flatMap({ Int($0) }) else {
        fail("条目的 sparkle:version 须为整数，实际为 “\(version ?? "")”")
    }

    return build
}

/// 读入一份清单，不加载外部实体
func readDocument(at path: String) -> XMLDocument {
    do {
        return try XMLDocument(contentsOf: URL(fileURLWithPath: path), options: .nodeLoadExternalEntitiesNever)
    } catch {
        fail("读取 \(path) 失败：\(error.localizedDescription)")
    }
}

/// 读取一份说明，换行统一为 LF
///
/// XML 解析时会把 CRLF 与单独的 CR 统一成 LF，NSXMLDocument 却不统一 CDATA 里的换行；
/// 先统一成 LF，清单里的说明不随解析器是否照做而变，写盘前的校验也按统一后的文本比对
func readNotes(at path: String) -> String {
    let content: String

    do {
        content = try String(contentsOfFile: path, encoding: .utf8)
    } catch {
        fail("读取 \(path) 失败：\(error.localizedDescription)")
    }

    // 先换 CRLF，再换剩下的单独 CR，CRLF 不会变成两个换行
    return content
        .replacingOccurrences(of: "\r\n", with: "\n")
        .replacingOccurrences(of: "\r", with: "\n")
}

/// 某种语言的内嵌说明：`<description xml:lang="…" sparkle:format="markdown">`，说明文本放在 CDATA 里
func descriptionElement(language: String, content: String) -> XMLElement {
    let element = XMLElement(name: "description")

    element.addAttribute(attribute(name: "xml:lang", value: language))
    element.addAttribute(attribute(name: "sparkle:format", value: "markdown"))

    element.setChildren(cdataNodes(for: content))
    return element
}

/// 按 Sparkle 读清单的方式解析序列化结果，确认新条目里每种语言恰好一份说明，且与读入的说明逐字节相同
func verifyDescriptions(in data: Data, expected notes: [String]) {
    guard
        let parsed = try? XMLDocument(data: data, options: .nodeLoadExternalEntitiesNever),
        let descriptions = try? parsed.nodes(forXPath: "/rss/channel/item[1]/description") as? [XMLElement]
    else {
        fail("无法解析改写后的清单")
    }

    for (language, content) in zip(languages, notes) {
        let matches = descriptions.filter {
            $0.attribute(forName: "xml:lang")?.stringValue == language
        }

        guard matches.count == 1, matches.first?.stringValue == content else {
            fail("改写后的清单里，\(language) 的说明与读入的文本不一致")
        }
    }
}

/// 把文本拆成一组 CDATA 节点，依次拼接即为原来的文本
///
/// CDATA 段里不能出现 `]]>`：文本里每出现一次，就从 `]]` 与 `>` 之间断开，分进前后两段
func cdataNodes(for content: String) -> [XMLNode] {
    var segments = content.components(separatedBy: "]]>")

    // 每个断开处，前一段补回 `]]`，后一段补回 `>`
    for index in segments.indices.dropLast() {
        segments[index] += "]]"
        segments[index + 1] = ">" + segments[index + 1]
    }

    return segments.map {
        let node = XMLNode(kind: .text, options: .nodeIsCDATA)
        node.stringValue = $0
        return node
    }
}

/// 按名称原样创建的属性节点，`xml:lang`、`sparkle:format` 这类带前缀的名称照原样写进清单
func attribute(name: String, value: String) -> XMLNode {
    let attribute = XMLNode(kind: .attribute)
    attribute.name = name
    attribute.stringValue = value
    return attribute
}

/// 向标准错误输出中文报错，并以非零状态退出
func fail(_ message: String) -> Never {
    FileHandle.standardError.write(Data("错误：\(message)\n".utf8))
    exit(1)
}
