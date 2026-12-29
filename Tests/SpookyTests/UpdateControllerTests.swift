import Foundation
import Testing

@testable import Spooky

// MARK: - UpdateControllerTests

/// `UpdateController` 的架构分流更新清单地址派生与基准 `Info.plist` 契约测试。
@Suite("UpdateController 更新清单分流测试")
struct UpdateControllerTests {
    /// 核对 `arm64` 与 `x86_64` 的清单地址派生、幂等性、边界透传、编译架构匹配以及基准 `Info.plist` 配置。
    @Test("按编译架构派生更新清单地址并保持基准源与边界行为一致")
    func feedURLResolutionAndBaselineContract() throws {
        let arm64Feed = "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast.xml"
        let x86_64Feed = "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast-x86_64.xml"

        // 1. 从基准 appcast.xml 分别派生 arm64 与 x86_64 轨道清单地址。
        #expect(
            UpdateController.resolvedFeedURLString(
                baseFeedURL: arm64Feed,
                feedFileName: "appcast.xml"
            ) == arm64Feed
        )
        #expect(
            UpdateController.resolvedFeedURLString(
                baseFeedURL: arm64Feed,
                feedFileName: "appcast-x86_64.xml"
            ) == x86_64Feed
        )

        // 2. 基准地址已指向 x86_64 轨道时保持幂等，开发包与发布包运行时语义一致。
        #expect(
            UpdateController.resolvedFeedURLString(
                baseFeedURL: x86_64Feed,
                feedFileName: "appcast-x86_64.xml"
            ) == x86_64Feed
        )
        #expect(
            UpdateController.resolvedFeedURLString(
                baseFeedURL: x86_64Feed,
                feedFileName: "appcast.xml"
            ) == arm64Feed
        )

        // 3. nil、空字符串、非法 URL 或无 scheme 的文本原样透传，不崩溃。
        #expect(
            UpdateController.resolvedFeedURLString(
                baseFeedURL: nil,
                feedFileName: "appcast-x86_64.xml"
            ) == nil
        )
        let emptyFeed = try #require(
            UpdateController.resolvedFeedURLString(
                baseFeedURL: "",
                feedFileName: "appcast-x86_64.xml"
            )
        )
        #expect(emptyFeed.isEmpty)
        #expect(
            UpdateController.resolvedFeedURLString(
                baseFeedURL: "http://[invalid",
                feedFileName: "appcast-x86_64.xml"
            ) == "http://[invalid"
        )
        #expect(
            UpdateController.resolvedFeedURLString(
                baseFeedURL: "not a url",
                feedFileName: "appcast-x86_64.xml"
            ) == "not a url"
        )

        // 4. 当前编译架构对应的清单文件名与预期一致。
        #if arch(x86_64)
        #expect(UpdateController.currentFeedFileName == "appcast-x86_64.xml")
        #else
        #expect(UpdateController.currentFeedFileName == "appcast.xml")
        #endif

        // 5. 仓库基准 Sources/Spooky/Info.plist 的 SUFeedURL 固定指向 arm64 兼容地址 appcast.xml。
        let packageRoot = URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()
            .deletingLastPathComponent()
            .deletingLastPathComponent()
        let plistData = try Data(contentsOf: packageRoot.appending(path: "Sources/Spooky/Info.plist"))
        let plist = try PropertyListSerialization.propertyList(from: plistData, format: nil) as? [String: Any]
        let configuredFeedURL = try #require(plist?["SUFeedURL"] as? String)

        #expect(configuredFeedURL == arm64Feed)
    }
}
