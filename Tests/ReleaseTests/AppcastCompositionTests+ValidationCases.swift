import Foundation
import Testing

// MARK: - AppcastCompositionTests + Strict Validation

extension AppcastCompositionTests {
    /// 核对新条目架构推断绝不静默跳过校验，并拦截多条目、多 `<channel>`、百分号编码、异常硬件要求、缺 `enclosure` 与畸形 XML。
    func verifyStrictNewItemArchitectureAndMalformedFeeds(
        in directory: URL,
        notes: URL,
        legacyPrevious: URL,
        x86PreviousWithArmMention: URL
    ) async throws {
        try await verifyStrictNewItemArchitectureInference(
            in: directory,
            notes: notes,
            legacyPrevious: legacyPrevious,
            x86PreviousWithArmMention: x86PreviousWithArmMention
        )
        try await verifyMalformedNewFeeds(in: directory, notes: notes)
        try await verifyX86MalformedPreviousFeeds(in: directory, notes: notes)
        try await verifyArm64MalformedPreviousFeeds(in: directory, notes: notes)
    }

    /// 核对 `--validate-previous-feed` 独立预检模式接受合法清单并拒绝跨架构或非法目标架构参数。
    func verifyValidatePreviousFeedMode(
        in directory: URL,
        legacyPrevious: URL,
        x86PreviousWithArmMention: URL
    ) async throws {
        let validArm = try await runValidatePreviousFeed(arch: "arm64", previous: legacyPrevious, in: directory)
        #expect(validArm.status == 0, "\(validArm.error)")

        let validX86 = try await runValidatePreviousFeed(
            arch: "x86_64",
            previous: x86PreviousWithArmMention,
            in: directory
        )
        #expect(validX86.status == 0, "\(validX86.error)")

        let crossArmIntoX86 = try await runValidatePreviousFeed(
            arch: "x86_64",
            previous: legacyPrevious,
            in: directory
        )
        #expect(crossArmIntoX86.status == 1)
        #expect(crossArmIntoX86.error.contains("包含非 x86_64 产物"))

        let crossX86IntoArm = try await runValidatePreviousFeed(
            arch: "arm64",
            previous: x86PreviousWithArmMention,
            in: directory
        )
        #expect(crossX86IntoArm.status == 1)
        #expect(crossX86IntoArm.error.contains("包含非 arm64 产物"))

        let invalidArch = try await runValidatePreviousFeed(
            arch: "universal",
            previous: legacyPrevious,
            in: directory
        )
        #expect(invalidArch.status == 1)

        // 空 <channel>、误写 <entry>、第 2 个 <channel> 为空以及非法通道 / 构建号均须被预检拒绝。
        let structuralAndMetadataCases: [(arch: String, name: String, xml: String)] = [
            // 频道无有效 <item>：空 <channel>、误写 <entry> 与第 2 个 <channel> 为空。
            ("arm64", "validate-arm-empty-channel.xml", makeEmptyChannelFeed()),
            ("x86_64", "validate-x86-empty-channel.xml", makeEmptyChannelFeed()),
            ("arm64", "validate-arm-entry-tag.xml", makeEntryInsteadOfItemFeed()),
            (
                "arm64",
                "validate-arm-second-empty-channel.xml",
                makeSecondChannelEmptyFeed(downloadFile: "Spooky-1.7.0-arm64.zip")
            ),
            (
                "x86_64",
                "validate-x86-second-empty-channel.xml",
                makeSecondChannelEmptyFeed(downloadFile: "Spooky-1.7.0-x86_64.zip")
            ),

            // 非法通道名与非整数构建号。
            (
                "arm64",
                "validate-arm-invalid-channel.xml",
                makeSingleItemFeed(
                    version: "1.7.0",
                    build: 23,
                    channel: "nightly",
                    downloadFile: "Spooky-1.7.0-arm64.zip",
                    hardwareRequirement: "arm64"
                )
            ),
            (
                "x86_64",
                "validate-x86-non-integer-version.xml",
                makeNonIntegerVersionFeed(downloadFile: "Spooky-1.7.0-x86_64.zip")
            ),
        ]

        for (arch, name, xml) in structuralAndMetadataCases {
            let feed = try writeXML(named: name, in: directory, content: xml)
            let result = try await runValidatePreviousFeed(arch: arch, previous: feed, in: directory)
            #expect(result.status == 1, "--validate-previous-feed \(arch) 应拒绝 \(name)")
        }
    }
}

// MARK: - Private Helpers

extension AppcastCompositionTests {
    /// 核对历史无后缀新条目归为 `arm64`（不跳过校验），未知后缀新条目无论是否带历史清单均直接拒绝。
    private func verifyStrictNewItemArchitectureInference(
        in directory: URL,
        notes: URL,
        legacyPrevious: URL,
        x86PreviousWithArmMention: URL
    ) async throws {
        // 历史无后缀新条目归为 arm64，传入 x86_64 历史清单时不得静默跳过校验。
        let legacyNoSuffixNewFeed = try writeXML(
            named: "generated-legacy-no-suffix-beta.xml",
            in: directory,
            content: makeSingleItemFeed(
                version: "1.8.0-beta.1",
                build: 25,
                channel: "beta",
                downloadFile: "Spooky-1.8.0-beta.1.zip",
                hardwareRequirement: nil
            )
        )
        let legacyNewOriginal = try Data(contentsOf: legacyNoSuffixNewFeed)

        let rejectX86IntoLegacyNew = try await runComposer(
            appcast: legacyNoSuffixNewFeed,
            notes: notes,
            previous: x86PreviousWithArmMention
        )
        #expect(rejectX86IntoLegacyNew.status == 1)
        #expect(rejectX86IntoLegacyNew.error.contains("包含非 arm64 产物"))
        #expect(try Data(contentsOf: legacyNoSuffixNewFeed) == legacyNewOriginal)

        // 未知后缀新条目无论是否传入上一份清单均直接报错拒绝。
        let unknownSuffixNewFeed = try writeXML(
            named: "generated-universal-beta.xml",
            in: directory,
            content: makeSingleItemFeed(
                version: "1.8.0-beta.1",
                build: 25,
                channel: "beta",
                downloadFile: "Spooky-1.8.0-universal.zip",
                hardwareRequirement: nil
            )
        )
        let unknownNewOriginal = try Data(contentsOf: unknownSuffixNewFeed)

        let rejectUnknownNew = try await runComposer(
            appcast: unknownSuffixNewFeed,
            notes: notes,
            previous: legacyPrevious
        )
        #expect(rejectUnknownNew.status == 1)
        #expect(rejectUnknownNew.error.contains("不符合架构命名规则"))
        #expect(try Data(contentsOf: unknownSuffixNewFeed) == unknownNewOriginal)

        let rejectUnknownNewWithoutPrevious = try await runComposer(
            appcast: unknownSuffixNewFeed,
            notes: notes
        )
        #expect(rejectUnknownNewWithoutPrevious.status == 1)
        #expect(rejectUnknownNewWithoutPrevious.error.contains("不符合架构命名规则"))
        #expect(try Data(contentsOf: unknownSuffixNewFeed) == unknownNewOriginal)
    }

    /// 核对新清单含多 `<channel>`、游离根子节点、非单 `<item>`、多 `<enclosure>`、空签名、冲突硬件要求或非法元数据时均被拒绝且不改动原文件。
    private func verifyMalformedNewFeeds(in directory: URL, notes: URL) async throws {
        for (name, xml, expectedError) in malformedNewFeedFixtures() {
            let newFeed = try writeXML(named: name, in: directory, content: xml)
            let original = try Data(contentsOf: newFeed)
            let result = try await runComposer(appcast: newFeed, notes: notes)

            #expect(result.status == 1, "composeAppcast 应拒绝新清单 \(name)")

            if let expectedError {
                #expect(
                    result.error.contains(expectedError),
                    "新清单 \(name) 报错应包含 “\(expectedError)”，实际为：\(result.error)"
                )
            }

            #expect(try Data(contentsOf: newFeed) == original, "拒绝新清单 \(name) 时不得改动原文件")
        }
    }

    /// 返回新生成清单应被 `composeAppcast` 拒绝的畸形与冲突样本集。
    private func malformedNewFeedFixtures() -> [(name: String, xml: String, expectedError: String?)] {
        [
            // 根结构与频道条目数量异常。
            ("new-two-channels.xml", makeTwoChannelValidX86Feed(), nil),
            ("new-stray-rss-child.xml", makeStrayRssChildFeed(), nil),
            ("new-empty-channel.xml", makeEmptyChannelFeed(), "须恰好包含一个 <item>"),
            (
                "new-two-items.xml",
                makeTwoItemFeed(firstFile: "Spooky-1.8.0-x86_64.zip", secondFile: "Spooky-1.7.0-x86_64.zip"),
                "须恰好包含一个 <item>"
            ),
            ("new-namespaced-item.xml", makeNamespacedItemFeed(downloadFile: "Spooky-1.8.0-x86_64.zip"), nil),

            // 多 <enclosure> 与空 / 空白 EdDSA 签名。
            ("new-two-enclosures-second-unsigned.xml", makeTwoEnclosureNewFeed(secondSigned: false), nil),
            ("new-two-enclosures-second-cross-arch.xml", makeTwoEnclosureNewFeed(secondSigned: true), nil),
            (
                "new-empty-signature.xml",
                makeCustomSignatureFeed(downloadFile: "Spooky-1.8.0-x86_64.zip", signature: ""),
                "安装包没有 EdDSA 签名"
            ),
            (
                "new-whitespace-signature.xml",
                makeCustomSignatureFeed(downloadFile: "Spooky-1.8.0-x86_64.zip", signature: "   \n\t "),
                "安装包没有 EdDSA 签名"
            ),

            // x86_64 新条目自身不得携带 <sparkle:hardwareRequirements>。
            (
                "new-x86-with-arm-hw.xml",
                makeSingleItemFeed(
                    version: "1.8.0",
                    build: 24,
                    channel: nil,
                    downloadFile: "Spooky-1.8.0-x86_64.zip",
                    hardwareRequirement: "arm64"
                ),
                "不得包含硬件要求"
            ),
            (
                "new-x86-with-x86-hw.xml",
                makeSingleItemFeed(
                    version: "1.8.0",
                    build: 24,
                    channel: nil,
                    downloadFile: "Spooky-1.8.0-x86_64.zip",
                    hardwareRequirement: "x86_64"
                ),
                "不得包含硬件要求"
            ),

            // arm64 新条目自身不得携带非法或空 <sparkle:hardwareRequirements>。
            (
                "new-arm-with-x86-hw.xml",
                makeSingleItemFeed(
                    version: "1.8.0",
                    build: 24,
                    channel: nil,
                    downloadFile: "Spooky-1.8.0-arm64.zip",
                    hardwareRequirement: "x86_64"
                ),
                "包含非 arm64 硬件要求"
            ),
            (
                "new-arm-with-empty-hw.xml",
                makeRawSingleItemFeed(
                    downloadFile: "Spooky-1.8.0-arm64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements/>"
                ),
                "包含非 arm64 硬件要求"
            ),

            // 新条目自身携带非法通道或非整数构建号（无历史清单时也须拦截）。
            (
                "new-invalid-channel.xml",
                makeSingleItemFeed(
                    version: "1.8.0",
                    build: 24,
                    channel: "nightly",
                    downloadFile: "Spooky-1.8.0-arm64.zip",
                    hardwareRequirement: "arm64"
                ),
                nil
            ),
            (
                "new-non-integer-version.xml",
                makeNonIntegerVersionFeed(downloadFile: "Spooky-1.8.0-x86_64.zip"),
                nil
            ),
        ]
    }

    /// 核对 `x86_64` 合成拒绝任意硬件要求、百分号编码 URL、空前缀文件名、多条目 / 多 channel 污染与畸形 XML。
    private func verifyX86MalformedPreviousFeeds(in directory: URL, notes: URL) async throws {
        let x86NewFeed = try writeXML(
            named: "generated-x86-edge.xml",
            in: directory,
            content: makeSingleItemFeed(
                version: "1.8.0-beta.1",
                build: 25,
                channel: "beta",
                downloadFile: "Spooky-1.8.0-beta.1-x86_64.zip",
                hardwareRequirement: nil
            )
        )
        let x86EdgeOriginal = try Data(contentsOf: x86NewFeed)

        for (name, xml) in x86MalformedFeedFixtures() {
            let feed = try writeXML(named: name, in: directory, content: xml)
            let result = try await runComposer(appcast: x86NewFeed, notes: notes, previous: feed)
            #expect(result.status == 1, "x86_64 合成应拒绝 \(name)")
            #expect(try Data(contentsOf: x86NewFeed) == x86EdgeOriginal)
        }
    }

    /// 核对 `arm64` 合成拒绝空标签、非法硬件要求、含子节点截断、百分号编码 URL、空前缀文件名与第 2 条跨架构污染。
    private func verifyArm64MalformedPreviousFeeds(in directory: URL, notes: URL) async throws {
        let arm64NewFeed = try writeXML(
            named: "generated-arm64-edge.xml",
            in: directory,
            content: makeSingleItemFeed(
                version: "1.8.0-beta.1",
                build: 25,
                channel: "beta",
                downloadFile: "Spooky-1.8.0-beta.1-arm64.zip",
                hardwareRequirement: "arm64"
            )
        )
        let arm64EdgeOriginal = try Data(contentsOf: arm64NewFeed)

        for (name, xml) in arm64MalformedFeedFixtures() {
            let feed = try writeXML(named: name, in: directory, content: xml)
            let result = try await runComposer(appcast: arm64NewFeed, notes: notes, previous: feed)
            #expect(result.status == 1, "arm64 合成应拒绝 \(name)")
            #expect(try Data(contentsOf: arm64NewFeed) == arm64EdgeOriginal)
        }
    }

    /// 返回 `x86_64` 轨道应拒绝的边界与畸形历史清单样本集。
    private func x86MalformedFeedFixtures() -> [(name: String, xml: String)] {
        [
            // 非法或空硬件要求标签。
            (
                "x86-hw-arm64e.xml",
                makeRawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-x86_64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements>arm64e</sparkle:hardwareRequirements>"
                )
            ),
            (
                "x86-hw-aarch64.xml",
                makeRawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-x86_64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements>aarch64</sparkle:hardwareRequirements>"
                )
            ),
            (
                "x86-hw-comma.xml",
                makeRawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-x86_64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements>,</sparkle:hardwareRequirements>"
                )
            ),

            // 空自闭合标签与声明自身架构的硬件要求。
            (
                "x86-hw-empty-self-closing.xml",
                makeRawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-x86_64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements/>"
                )
            ),
            (
                "x86-hw-x86.xml",
                makeRawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-x86_64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements>x86_64</sparkle:hardwareRequirements>"
                )
            ),

            // 百分号编码 URL 与空前缀文件名。
            (
                "x86-percent-encoded-dot.xml",
                makeRawSingleItemFeed(downloadFile: "Spooky-1.7.0-x86_64%2Ezip", hardwareTag: nil)
            ),
            (
                "x86-percent-encoded-slash.xml",
                makeRawSingleItemFeed(downloadFile: "foo%2FSpooky-1.7.0-x86_64.zip", hardwareTag: nil)
            ),
            (
                "x86-empty-prefix.xml",
                makeRawSingleItemFeed(downloadFile: "-x86_64.zip", hardwareTag: nil)
            ),

            // 空 channel、误写 entry、第 2 个 channel 为空、非法元数据、多条目、多 channel 污染、异常根结构、缺 enclosure 与畸形 XML。
            ("x86-empty-channel.xml", makeEmptyChannelFeed()),
            ("x86-entry-instead-of-item.xml", makeEntryInsteadOfItemFeed()),
            (
                "x86-second-channel-empty.xml",
                makeSecondChannelEmptyFeed(downloadFile: "Spooky-1.7.0-x86_64.zip")
            ),
            ("x86-namespaced-item.xml", makeNamespacedItemFeed(downloadFile: "Spooky-1.7.0-x86_64.zip")),
            ("x86-non-integer-version.xml", makeNonIntegerVersionFeed(downloadFile: "Spooky-1.7.0-x86_64.zip")),
            (
                "x86-second-item-cross-arch.xml",
                makeTwoItemFeed(firstFile: "Spooky-1.7.0-x86_64.zip", secondFile: "Spooky-1.6.0-arm64.zip")
            ),
            ("x86-second-channel-cross-arch.xml", makeTwoChannelCrossArchFeed()),
            ("x86-stray-rss-child.xml", makeStrayRssChildFeed()),
            ("x86-missing-enclosure.xml", makeMissingEnclosureFeed()),
            ("x86-malformed.xml", "<rss><channel><item><title>broken"),
        ]
    }

    /// 返回 `arm64` 轨道应拒绝的边界与畸形历史清单样本集。
    private func arm64MalformedFeedFixtures() -> [(name: String, xml: String)] {
        [
            // 空标签与含空逗号段的硬件要求。
            (
                "arm-hw-empty-self-closing.xml",
                makeRawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-arm64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements/>"
                )
            ),
            (
                "arm-hw-comma.xml",
                makeRawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-arm64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements>,</sparkle:hardwareRequirements>"
                )
            ),
            (
                "arm-hw-trailing-comma.xml",
                makeRawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-arm64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements>arm64,</sparkle:hardwareRequirements>"
                )
            ),

            // 非 arm64 标识与嵌套 XML 子元素截断。
            (
                "arm-hw-arm64e.xml",
                makeRawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-arm64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements>arm64e</sparkle:hardwareRequirements>"
                )
            ),
            (
                "arm-hw-aarch64.xml",
                makeRawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-arm64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements>aarch64</sparkle:hardwareRequirements>"
                )
            ),
            (
                "arm-hw-child-node.xml",
                makeRawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-arm64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements>arm64<x/>x86_64</sparkle:hardwareRequirements>"
                )
            ),

            // 空 channel、第 2 个 channel 为空与非法通道元数据。
            ("arm-empty-channel.xml", makeEmptyChannelFeed()),
            (
                "arm-second-channel-empty.xml",
                makeSecondChannelEmptyFeed(downloadFile: "Spooky-1.7.0-arm64.zip")
            ),
            (
                "arm-invalid-channel.xml",
                makeSingleItemFeed(
                    version: "1.7.0",
                    build: 23,
                    channel: "nightly",
                    downloadFile: "Spooky-1.7.0-arm64.zip",
                    hardwareRequirement: "arm64"
                )
            ),

            // 百分号编码 URL、空前缀文件名与第 2 条跨架构污染。
            (
                "arm-percent-encoded.xml",
                makeRawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-arm64%2Ezip",
                    hardwareTag: "<sparkle:hardwareRequirements>arm64</sparkle:hardwareRequirements>"
                )
            ),
            (
                "arm-empty-prefix.xml",
                makeRawSingleItemFeed(
                    downloadFile: "-arm64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements>arm64</sparkle:hardwareRequirements>"
                )
            ),
            (
                "arm-second-item-cross-arch.xml",
                makeTwoItemFeed(firstFile: "Spooky-1.7.0-arm64.zip", secondFile: "Spooky-1.6.0-x86_64.zip")
            ),
        ]
    }

    /// 构造包含两个 `<item>` 的清单，用于验证第 2 条跨架构污染不会被漏放。
    private func makeTwoItemFeed(firstFile: String, secondFile: String) -> String {
        """
        <?xml version="1.0" standalone="yes"?>
        <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
            <channel>
                <title>Spooky</title>
                <item>
                    <title>1.7.0</title>
                    <sparkle:version>23</sparkle:version>
                    <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.7.0/\(
                        firstFile
                    )" length="100" type="application/octet-stream" sparkle:edSignature="c3RhYmxl"></enclosure>
                </item>
                <item>
                    <title>1.6.0</title>
                    <sparkle:version>22</sparkle:version>
                    <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.6.0/\(
                        secondFile
                    )" length="100" type="application/octet-stream" sparkle:edSignature="c3RhYmxl"></enclosure>
                </item>
            </channel>
        </rss>
        """
    }

    /// 构造第 2 个 `<channel>` 含跨架构条目的清单。
    private func makeTwoChannelCrossArchFeed() -> String {
        """
        <?xml version="1.0" standalone="yes"?>
        <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
            <channel>
                <title>Spooky</title>
                <item>
                    <title>1.7.0</title>
                    <sparkle:version>23</sparkle:version>
                    <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.7.0/Spooky-1.7.0-x86_64.zip" length="100" type="application/octet-stream" sparkle:edSignature="c3RhYmxl"></enclosure>
                </item>
            </channel>
            <channel>
                <title>Spooky Secondary</title>
                <item>
                    <title>1.6.0</title>
                    <sparkle:version>22</sparkle:version>
                    <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.6.0/Spooky-1.6.0-arm64.zip" length="100" type="application/octet-stream" sparkle:edSignature="c3RhYmxl"></enclosure>
                </item>
            </channel>
        </rss>
        """
    }

    /// 构造 `/rss` 根下含不在 `<channel>` 内子元素的异常清单。
    private func makeStrayRssChildFeed() -> String {
        """
        <?xml version="1.0" standalone="yes"?>
        <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
            <channel>
                <title>Spooky</title>
                <item>
                    <title>1.7.0</title>
                    <sparkle:version>23</sparkle:version>
                    <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.7.0/Spooky-1.7.0-x86_64.zip" length="100" type="application/octet-stream" sparkle:edSignature="c3RhYmxl"></enclosure>
                </item>
            </channel>
            <item>
                <title>Stray</title>
            </item>
        </rss>
        """
    }

    /// 构造包含缺少 `<enclosure>` 条目的清单。
    private func makeMissingEnclosureFeed() -> String {
        """
        <?xml version="1.0" standalone="yes"?>
        <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
            <channel>
                <title>Spooky</title>
                <item>
                    <title>1.7.0</title>
                    <sparkle:version>23</sparkle:version>
                </item>
            </channel>
        </rss>
        """
    }

    /// 构造不含任何 `<item>` 的空 `<channel>` 清单。
    private func makeEmptyChannelFeed() -> String {
        """
        <?xml version="1.0" standalone="yes"?>
        <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
            <channel>
                <title>Spooky</title>
            </channel>
        </rss>
        """
    }

    /// 构造把 `<item>` 误写为 `<entry>`（即 0 个 `<item>`）的清单。
    private func makeEntryInsteadOfItemFeed() -> String {
        """
        <?xml version="1.0" standalone="yes"?>
        <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
            <channel>
                <title>Spooky</title>
                <entry>
                    <title>1.7.0</title>
                </entry>
            </channel>
        </rss>
        """
    }

    /// 构造含两个 `<channel>` 且第 2 个 `<channel>` 为空的清单。
    private func makeSecondChannelEmptyFeed(downloadFile: String) -> String {
        """
        <?xml version="1.0" standalone="yes"?>
        <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
            <channel>
                <title>Spooky</title>
                <item>
                    <title>1.7.0</title>
                    <sparkle:version>23</sparkle:version>
                    <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.7.0/\(
                        downloadFile
                    )" length="100" type="application/octet-stream" sparkle:edSignature="c3RhYmxl"></enclosure>
                </item>
            </channel>
            <channel>
                <title>Spooky Empty Secondary</title>
            </channel>
        </rss>
        """
    }

    /// 构造包含两个合法 `x86_64` `<channel>` 的新清单。
    private func makeTwoChannelValidX86Feed() -> String {
        """
        <?xml version="1.0" standalone="yes"?>
        <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
            <channel>
                <title>Spooky</title>
                <item>
                    <title>1.8.0</title>
                    <sparkle:version>24</sparkle:version>
                    <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.8.0/Spooky-1.8.0-x86_64.zip" length="100" type="application/octet-stream" sparkle:edSignature="c3RhYmxl"></enclosure>
                </item>
            </channel>
            <channel>
                <title>Spooky Extra</title>
                <item>
                    <title>1.7.0</title>
                    <sparkle:version>23</sparkle:version>
                    <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.7.0/Spooky-1.7.0-x86_64.zip" length="100" type="application/octet-stream" sparkle:edSignature="c3RhYmxl"></enclosure>
                </item>
            </channel>
        </rss>
        """
    }

    /// 构造 `<item>` 带有额外命名空间的清单。
    private func makeNamespacedItemFeed(downloadFile: String) -> String {
        """
        <?xml version="1.0" standalone="yes"?>
        <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
            <channel>
                <title>Spooky</title>
                <item xmlns="http://example.com/ns">
                    <title>1.8.0</title>
                    <sparkle:version>24</sparkle:version>
                    <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.8.0/\(
                        downloadFile
                    )" length="100" type="application/octet-stream" sparkle:edSignature="c3RhYmxl"></enclosure>
                </item>
            </channel>
        </rss>
        """
    }

    /// 构造新 `<item>` 含两个 `<enclosure>` 的清单：第 1 个为合法已签 `x86_64`，第 2 个为未签或跨架构 `arm64`。
    private func makeTwoEnclosureNewFeed(secondSigned: Bool) -> String {
        let secondEnclosure =
            if secondSigned {
                """
                <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.8.0/Spooky-1.8.0-arm64.zip" length="100" type="application/octet-stream" sparkle:edSignature="c3RhYmxl"></enclosure>
                """
            } else {
                """
                <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.8.0/Spooky-1.8.0-x86_64.zip" length="100" type="application/octet-stream"></enclosure>
                """
            }

        return """
            <?xml version="1.0" standalone="yes"?>
            <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
                <channel>
                    <title>Spooky</title>
                    <item>
                        <title>1.8.0</title>
                        <sparkle:version>24</sparkle:version>
                        <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.8.0/Spooky-1.8.0-x86_64.zip" length="100" type="application/octet-stream" sparkle:edSignature="c3RhYmxl"></enclosure>
                        \(secondEnclosure)
                    </item>
                </channel>
            </rss>
            """
    }

    /// 构造自定义 `sparkle:edSignature` 属性值的单条目清单。
    private func makeCustomSignatureFeed(downloadFile: String, signature: String) -> String {
        """
        <?xml version="1.0" standalone="yes"?>
        <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
            <channel>
                <title>Spooky</title>
                <item>
                    <title>1.8.0</title>
                    <sparkle:version>24</sparkle:version>
                    <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.8.0/\(
                        downloadFile
                    )" length="100" type="application/octet-stream" sparkle:edSignature="\(signature)"></enclosure>
                </item>
            </channel>
        </rss>
        """
    }

    /// 构造 `sparkle:version` 非整数的单条目清单。
    private func makeNonIntegerVersionFeed(downloadFile: String) -> String {
        """
        <?xml version="1.0" standalone="yes"?>
        <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
            <channel>
                <title>Spooky</title>
                <item>
                    <title>1.7.0</title>
                    <sparkle:version>abc</sparkle:version>
                    <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.7.0/\(
                        downloadFile
                    )" length="100" type="application/octet-stream" sparkle:edSignature="c3RhYmxl"></enclosure>
                </item>
            </channel>
        </rss>
        """
    }

    /// 构造单条目原始 XML 文本，允许直接插入任意 `<sparkle:hardwareRequirements>` 片段。
    private func makeRawSingleItemFeed(downloadFile: String, hardwareTag: String?) -> String {
        let hardwareLine = hardwareTag.map { "            \($0)\n" } ?? ""

        return """
            <?xml version="1.0" standalone="yes"?>
            <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
                <channel>
                    <title>Spooky</title>
                    <item>
                        <title>1.7.0</title>
                        <sparkle:version>23</sparkle:version>
                        <sparkle:shortVersionString>1.7.0</sparkle:shortVersionString>
            \(hardwareLine)            <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.7.0/\(
            downloadFile
            )" length="100" type="application/octet-stream" sparkle:edSignature="c3RhYmxl"></enclosure>
                    </item>
                </channel>
            </rss>
            """
    }
}
