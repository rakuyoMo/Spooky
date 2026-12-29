import Foundation
import Testing

// MARK: - AppcastScriptTests

/// `scripts/release/appcast.sh` 与 `scripts/bundle/bundle.sh` 的分架构产物命名、更新清单合成与防错门禁测试。
@Suite("分架构更新清单与打包参数门禁测试")
struct AppcastScriptTests {
    /// 验证 `arm64` 与 `x86_64` 分别产出对应架构的压缩包、更新清单、更新说明与历史稳定版条目。
    @Test("appcast.sh 按目标架构产出双轨安装包与更新清单")
    func generatesPerArchitectureArchivesAndFeeds() async throws {
        let env = try await AppcastStubEnv()
        defer { env.cleanup() }

        try await verifyArm64StableOutput(in: env)
        try await verifyX86_64BetaOutput(in: env)
        try await verifyArm64LegacyPreviousFeed(in: env)
        try await verifyPreviousFeedDescriptionMentionsBothArchitectures(in: env)
    }

    /// 验证输出目录与 App 父目录共用时保留输入与旁路产物，并拒绝与 App 重叠或指向非目录的输出路径。
    @Test("appcast.sh 隔离暂存目录并保护输出目录边界")
    func isolatesStagingDirectoryAndGuardsOutputPaths() async throws {
        let env = try await AppcastStubEnv()
        defer { env.cleanup() }

        try await verifySharedParentOutputDirectoryPreservesExistingFiles(in: env)
        try await verifyRejectsOverlappingOrNonDirectoryOutputPaths(in: env)
        try await verifyMidflightFailureAndSigtermPreserveOutputDirectory(in: env)
    }

    /// 验证架构不符、`SUFeedURL` 错配、历史清单跨架构污染以及非法参数均被入口门禁拒绝，且不清空目标输出目录。
    @Test("appcast.sh 与 bundle.sh 拒绝架构错配、清单串线与非法参数")
    func rejectsMismatchedArchitecturesFeedsAndInvalidArguments() async throws {
        let env = try await AppcastStubEnv()
        defer { env.cleanup() }

        let arm64App = try env.makeApp(
            name: "valid-arm64",
            arch: "arm64",
            version: "1.8.0-beta.1",
            build: "25",
            feedURL: "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast.xml"
        )
        let x86App = try env.makeApp(
            name: "valid-x86_64",
            arch: "x86_64",
            version: "1.8.0-beta.1",
            build: "25",
            feedURL: "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast-x86_64.xml"
        )

        // 预先在输出目录放入哨兵文件，确认入口门禁失败时不会破坏已有目录内容。
        let guardedOut = env.workRoot.appending(path: "out/guarded", directoryHint: .isDirectory)
        let sentinel = guardedOut.appending(path: "sentinel.txt")
        try FileManager.default.createDirectory(at: guardedOut, withIntermediateDirectories: true)
        try Data("keep\n".utf8).write(to: sentinel)

        try await verifyArchitectureAndFeedMismatches(
            in: env,
            arm64App: arm64App,
            x86App: x86App,
            guardedOut: guardedOut,
            sentinel: sentinel
        )
        try await verifyCrossArchitecturePreviousFeeds(
            in: env,
            arm64App: arm64App,
            x86App: x86App,
            guardedOut: guardedOut,
            sentinel: sentinel
        )
        try await verifyInvalidScriptArguments(in: env)
    }
}

// MARK: - Assertions

extension AppcastScriptTests {
    /// 核对 `arm64` 稳定版产出 `Spooky-1.8.0-arm64.zip` 与 `appcast.xml` 并重签。
    private func verifyArm64StableOutput(in env: AppcastStubEnv) async throws {
        let arm64App = try env.makeApp(
            name: "arm64-stable",
            arch: "arm64",
            version: "1.8.0",
            build: "24",
            feedURL: "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast.xml"
        )
        let arm64Out = env.workRoot.appending(path: "out/arm64-stable", directoryHint: .isDirectory)

        let arm64Result = try await env.runAppcast([
            "--arch", "arm64",
            "--app", arm64App.path,
            "--output-dir", arm64Out.path,
        ])
        #expect(arm64Result.status == 0, "\(arm64Result.error)")

        let arm64Zip = arm64Out.appending(path: "Spooky-1.8.0-arm64.zip")
        let arm64Feed = arm64Out.appending(path: "appcast.xml")
        #expect(FileManager.default.fileExists(atPath: arm64Zip.path))
        #expect(FileManager.default.fileExists(atPath: arm64Feed.path))
        #expect(!FileManager.default.fileExists(atPath: arm64Out.appending(path: "appcast-x86_64.xml").path))

        let arm64XML = try String(contentsOf: arm64Feed, encoding: .utf8)
        #expect(arm64XML.contains("https://github.com/rakuyoMo/Spooky/releases/download/v1.8.0/Spooky-1.8.0-arm64.zip"))
        #expect(arm64XML.contains("<sparkle:hardwareRequirements>arm64</sparkle:hardwareRequirements>"))
        #expect(arm64XML.contains("xml:lang=\"zh-Hans\""))
        #expect(arm64XML.contains("<!-- signed-by-stub -->"))

        let arm64Log = try env.consumeLog()
        #expect(arm64Log.contains("sign_update --ed-key-file=- "))
        #expect(arm64Log.contains("/appcast.xml"))
        #expect(!arm64Log.contains(arm64Out.path))
    }

    /// 核对 `x86_64` 公测版产出 `Spooky-1.8.0-beta.1-x86_64.zip` 与 `appcast-x86_64.xml`，并携带历史稳定版条目。
    private func verifyX86_64BetaOutput(in env: AppcastStubEnv) async throws {
        let x86App = try env.makeApp(
            name: "x86-beta",
            arch: "x86_64",
            version: "1.8.0-beta.1",
            build: "25",
            feedURL: "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast-x86_64.xml"
        )
        let x86Previous = try env.writePreviousFeed(
            named: "previous-x86_64.xml",
            downloadFile: "Spooky-1.7.0-x86_64.zip",
            hardwareRequirement: nil
        )
        let x86Out = env.workRoot.appending(path: "out/x86-beta", directoryHint: .isDirectory)

        let x86Result = try await env.runAppcast([
            "--arch", "x86_64",
            "--app", x86App.path,
            "--output-dir", x86Out.path,
            x86Previous.path,
        ])
        #expect(x86Result.status == 0, "\(x86Result.error)")

        let x86Zip = x86Out.appending(path: "Spooky-1.8.0-beta.1-x86_64.zip")
        let x86Feed = x86Out.appending(path: "appcast-x86_64.xml")
        #expect(FileManager.default.fileExists(atPath: x86Zip.path))
        #expect(FileManager.default.fileExists(atPath: x86Feed.path))
        #expect(!FileManager.default.fileExists(atPath: x86Out.appending(path: "appcast.xml").path))

        let x86XML = try String(contentsOf: x86Feed, encoding: .utf8)
        #expect(
            x86XML
                .contains("https://github.com/rakuyoMo/Spooky/releases/download/v1.8.0-beta.1/Spooky-1.8.0-beta.1-x86_64.zip")
        )
        #expect(!x86XML.contains("<sparkle:hardwareRequirements>arm64</sparkle:hardwareRequirements>"))
        #expect(x86XML.contains("<sparkle:channel>beta</sparkle:channel>"))
        #expect(x86XML.contains("Spooky-1.7.0-x86_64.zip"))
        #expect(x86XML.contains("xml:lang=\"ja\""))
        #expect(x86XML.contains("<!-- signed-by-stub -->"))

        let x86Log = try env.consumeLog()
        #expect(x86Log.contains("--channel=beta"))
        #expect(x86Log.contains("sign_update --ed-key-file=- "))
        #expect(x86Log.contains("/appcast-x86_64.xml"))
        #expect(!x86Log.contains(x86Out.path))
    }

    /// 核对 `arm64` 公测版兼容未带架构后缀的历史稳定版 `appcast.xml`。
    private func verifyArm64LegacyPreviousFeed(in env: AppcastStubEnv) async throws {
        let arm64BetaApp = try env.makeApp(
            name: "arm64-beta",
            arch: "arm64",
            version: "1.8.0-beta.1",
            build: "25",
            feedURL: "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast.xml"
        )
        let legacyPrevious = try env.writePreviousFeed(
            named: "previous-legacy.xml",
            downloadFile: "Spooky-1.7.0.zip",
            hardwareRequirement: nil
        )
        let arm64BetaOut = env.workRoot.appending(path: "out/arm64-beta", directoryHint: .isDirectory)

        let legacyResult = try await env.runAppcast([
            "--arch", "arm64",
            "--app", arm64BetaApp.path,
            "--output-dir", arm64BetaOut.path,
            legacyPrevious.path,
        ])
        #expect(legacyResult.status == 0, "\(legacyResult.error)")

        let arm64BetaXML = try String(contentsOf: arm64BetaOut.appending(path: "appcast.xml"), encoding: .utf8)
        #expect(arm64BetaXML.contains("Spooky-1.8.0-beta.1-arm64.zip"))
        #expect(arm64BetaXML.contains("Spooky-1.7.0.zip"))
    }

    /// 核对合法同架构历史清单在 `<description>` 正文提及另一架构压缩包文件名或硬件要求文本时不被误拦。
    private func verifyPreviousFeedDescriptionMentionsBothArchitectures(in env: AppcastStubEnv) async throws {
        let dualArchNotes = """
            ### Release Notes

            - Apple Silicon: `Spooky-1.7.0-arm64.zip`
            - Hardware tag example: `<sparkle:hardwareRequirements>arm64</sparkle:hardwareRequirements>`
            - Intel: `Spooky-1.7.0-x86_64.zip`
            """

        let arm64BetaApp = try env.makeApp(
            name: "arm64-desc-mention",
            arch: "arm64",
            version: "1.8.0-beta.1",
            build: "25",
            feedURL: "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast.xml"
        )
        let arm64PreviousWithMention = try env.writePreviousFeed(
            named: "arm64-with-x86-mention.xml",
            downloadFile: "Spooky-1.7.0-arm64.zip",
            hardwareRequirement: "arm64",
            description: dualArchNotes
        )
        let arm64Out = env.workRoot.appending(path: "out/arm64-desc-mention", directoryHint: .isDirectory)

        let arm64Result = try await env.runAppcast([
            "--arch", "arm64",
            "--app", arm64BetaApp.path,
            "--output-dir", arm64Out.path,
            arm64PreviousWithMention.path,
        ])
        #expect(arm64Result.status == 0, "\(arm64Result.error)")

        let arm64XML = try String(contentsOf: arm64Out.appending(path: "appcast.xml"), encoding: .utf8)
        #expect(arm64XML.contains("Spooky-1.8.0-beta.1-arm64.zip"))
        #expect(arm64XML.contains("Spooky-1.7.0-arm64.zip"))

        let x86BetaApp = try env.makeApp(
            name: "x86-desc-mention",
            arch: "x86_64",
            version: "1.8.0-beta.1",
            build: "25",
            feedURL: "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast-x86_64.xml"
        )
        let x86PreviousWithMention = try env.writePreviousFeed(
            named: "x86-with-arm-mention.xml",
            downloadFile: "Spooky-1.7.0-x86_64.zip",
            hardwareRequirement: nil,
            description: dualArchNotes
        )
        let x86Out = env.workRoot.appending(path: "out/x86-desc-mention", directoryHint: .isDirectory)

        let x86Result = try await env.runAppcast([
            "--arch", "x86_64",
            "--app", x86BetaApp.path,
            "--output-dir", x86Out.path,
            x86PreviousWithMention.path,
        ])
        #expect(x86Result.status == 0, "\(x86Result.error)")

        let x86XML = try String(contentsOf: x86Out.appending(path: "appcast-x86_64.xml"), encoding: .utf8)
        #expect(x86XML.contains("Spooky-1.8.0-beta.1-x86_64.zip"))
        #expect(x86XML.contains("Spooky-1.7.0-x86_64.zip"))
    }

    /// 核对 `--output-dir` 与 `--app` 所在目录重合（如默认 `build/Spooky.app` 配 `build`）时不删除输入 App 与同目录旁路文件。
    private func verifySharedParentOutputDirectoryPreservesExistingFiles(in env: AppcastStubEnv) async throws {
        let sharedDir = env.workRoot.appending(path: "build", directoryHint: .isDirectory)
        let appInSharedDir = try env.makeApp(
            at: sharedDir.appending(path: "Spooky.app", directoryHint: .isDirectory),
            arch: "arm64",
            version: "1.8.0",
            build: "24",
            feedURL: "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast.xml"
        )

        let dsymDir = sharedDir.appending(path: "Spooky.dSYM", directoryHint: .isDirectory)
        let dsymSentinel = dsymDir.appending(path: "sentinel")
        let siblingSentinel = sharedDir.appending(path: "unrelated.txt")
        try FileManager.default.createDirectory(at: dsymDir, withIntermediateDirectories: true)
        try Data("dsym-keep\n".utf8).write(to: dsymSentinel)
        try Data("sibling-keep\n".utf8).write(to: siblingSentinel)

        let result = try await env.runAppcast([
            "--arch", "arm64",
            "--app", "build/Spooky.app",
            "--output-dir", "build",
        ])
        #expect(result.status == 0, "\(result.error)")

        #expect(FileManager.default.fileExists(atPath: sharedDir.appending(path: "Spooky-1.8.0-arm64.zip").path))
        #expect(FileManager.default.fileExists(atPath: sharedDir.appending(path: "appcast.xml").path))
        #expect(FileManager.default.fileExists(atPath: appInSharedDir.appending(path: "Contents/MacOS/Spooky").path))
        #expect(try String(contentsOf: dsymSentinel, encoding: .utf8) == "dsym-keep\n")
        #expect(try String(contentsOf: siblingSentinel, encoding: .utf8) == "sibling-keep\n")

        // 将上一次落盘在 build/appcast.xml 的清单作为同路径 previous_feed 再次更新，确认原子替换且历史条目保留。
        let betaApp = try env.makeApp(
            name: "shared-in-place-beta",
            arch: "arm64",
            version: "1.8.0-beta.1",
            build: "25",
            feedURL: "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast.xml"
        )
        let inPlaceResult = try await env.runAppcast([
            "--arch", "arm64",
            "--app", betaApp.path,
            "--output-dir", "build",
            "build/appcast.xml",
        ])
        #expect(inPlaceResult.status == 0, "\(inPlaceResult.error)")

        let updatedFeedXML = try String(contentsOf: sharedDir.appending(path: "appcast.xml"), encoding: .utf8)
        #expect(updatedFeedXML.contains("Spooky-1.8.0-beta.1-arm64.zip"))
        #expect(updatedFeedXML.contains("Spooky-1.8.0-arm64.zip"))
        #expect(try String(contentsOf: dsymSentinel, encoding: .utf8) == "dsym-keep\n")
        #expect(try String(contentsOf: siblingSentinel, encoding: .utf8) == "sibling-keep\n")

        // 核对同目录临时文件原子落盘后的产物权限为 0644，且目标目录内无残留 `.tmp.` 文件。
        let betaZipPath = sharedDir.appending(path: "Spooky-1.8.0-beta.1-arm64.zip").path
        let updatedFeedPath = sharedDir.appending(path: "appcast.xml").path
        #expect(try posixPermissions(atPath: betaZipPath) == 0o644)
        #expect(try posixPermissions(atPath: updatedFeedPath) == 0o644)
        #expect(try hasNoTempArtifacts(in: sharedDir))
    }

    /// 核对 `--output-dir` 遇重叠路径、未折叠非目录 / 不存在 `..` 段、悬空软链、产物占位目录与重叠 `previous_feed` 时
    /// 均在入口门禁即拒绝（不触发 `generate_appcast`），且 `bundle.sh` 同步遵守相同逐段校验规则。
    private func verifyRejectsOverlappingOrNonDirectoryOutputPaths(in env: AppcastStubEnv) async throws {
        let appURL = try env.makeApp(
            name: "overlap-guard",
            arch: "arm64",
            version: "1.8.0",
            build: "24",
            feedURL: "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast.xml"
        )
        let appInfoPlist = appURL.appending(path: "Contents/Info.plist")
        let originalPlistData = try Data(contentsOf: appInfoPlist)

        // 先清空日志，后续每个入口门禁负向用例都断言未调用任何 Sparkle 工具。
        _ = try env.consumeLog()

        // 输出目录等于 App 目录本身。
        let sameAsApp = try await env.runAppcast([
            "--arch", "arm64",
            "--app", appURL.path,
            "--output-dir", appURL.path,
        ])
        #expect(sameAsApp.status != 0)
        #expect(try env.consumeLog().isEmpty)
        #expect(FileManager.default.fileExists(atPath: appInfoPlist.path))
        #expect(try Data(contentsOf: appInfoPlist) == originalPlistData)

        // 输出目录位于 App 目录内部。
        let insideApp = try await env.runAppcast([
            "--arch", "arm64",
            "--app", appURL.path,
            "--output-dir", appURL.appending(path: "Contents").path,
        ])
        #expect(insideApp.status != 0)
        #expect(try env.consumeLog().isEmpty)
        #expect(FileManager.default.fileExists(atPath: appInfoPlist.path))
        #expect(try Data(contentsOf: appInfoPlist) == originalPlistData)

        try await verifyUnfoldedOutputDirectoryGuards(in: env, appURL: appURL)
        try await verifyOutputTargetCollisions(in: env, appURL: appURL)
    }

    /// 核对 App 实际二进制架构或 `SUFeedURL` 与 `--arch` 不符时被拒绝且不清空输出目录。
    private func verifyArchitectureAndFeedMismatches(
        in env: AppcastStubEnv,
        arm64App: URL,
        x86App: URL,
        guardedOut: URL,
        sentinel: URL
    ) async throws {
        let x86WrongFeedApp = try env.makeApp(
            name: "wrong-feed-x86_64",
            arch: "x86_64",
            version: "1.8.0-beta.1",
            build: "25",
            feedURL: "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast.xml"
        )
        let arm64WrongFeedApp = try env.makeApp(
            name: "wrong-feed-arm64",
            arch: "arm64",
            version: "1.8.0-beta.1",
            build: "25",
            feedURL: "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast-x86_64.xml"
        )

        let archMismatchX86 = try await env.runAppcast([
            "--arch", "x86_64",
            "--app", arm64App.path,
            "--output-dir", guardedOut.path,
        ])
        #expect(archMismatchX86.status != 0)
        #expect(archMismatchX86.error.contains("与目标架构 “x86_64” 不一致"))
        #expect(FileManager.default.fileExists(atPath: sentinel.path))

        let archMismatchArm = try await env.runAppcast([
            "--arch", "arm64",
            "--app", x86App.path,
            "--output-dir", guardedOut.path,
        ])
        #expect(archMismatchArm.status != 0)
        #expect(archMismatchArm.error.contains("与目标架构 “arm64” 不一致"))

        let feedMismatchX86 = try await env.runAppcast([
            "--arch", "x86_64",
            "--app", x86WrongFeedApp.path,
            "--output-dir", guardedOut.path,
        ])
        #expect(feedMismatchX86.status != 0)
        #expect(feedMismatchX86.error.contains("SUFeedURL 须以 /appcast-x86_64.xml 结尾"))

        let feedMismatchArm = try await env.runAppcast([
            "--arch", "arm64",
            "--app", arm64WrongFeedApp.path,
            "--output-dir", guardedOut.path,
        ])
        #expect(feedMismatchArm.status != 0)
        #expect(feedMismatchArm.error.contains("SUFeedURL 须以 /appcast.xml 结尾"))
    }

    /// 核对传入跨架构历史清单时立即拒绝且不破坏目标目录。
    private func verifyCrossArchitecturePreviousFeeds(
        in env: AppcastStubEnv,
        arm64App: URL,
        x86App: URL,
        guardedOut: URL,
        sentinel: URL
    ) async throws {
        try await verifyCrossArchitectureFeedsForX86_64(
            in: env,
            x86App: x86App,
            guardedOut: guardedOut
        )
        try await verifyCrossArchitectureFeedsForArm64(
            in: env,
            arm64App: arm64App,
            guardedOut: guardedOut
        )
        #expect(FileManager.default.fileExists(atPath: sentinel.path))
    }

    /// 核对 `x86_64` 轨道拒绝含 `arm64` 硬件要求、`arm64` 安装包以及无后缀旧版安装包的上一份清单。
    private func verifyCrossArchitectureFeedsForX86_64(
        in env: AppcastStubEnv,
        x86App: URL,
        guardedOut: URL
    ) async throws {
        let armHardwareFeed = try env.writePreviousFeed(
            named: "arm64-hw.xml",
            downloadFile: "Spooky-1.7.0-x86_64.zip",
            hardwareRequirement: "arm64"
        )
        let armZipFeed = try env.writePreviousFeed(
            named: "arm64-zip.xml",
            downloadFile: "Spooky-1.7.0-arm64.zip",
            hardwareRequirement: nil
        )
        let legacyArm64Feed = try env.writePreviousFeed(
            named: "legacy-arm64-no-suffix.xml",
            downloadFile: "Spooky-1.7.0.zip",
            hardwareRequirement: nil
        )

        _ = try env.consumeLog()

        let rejectArmHardware = try await env.runAppcast([
            "--arch", "x86_64",
            "--app", x86App.path,
            "--output-dir", guardedOut.path,
            armHardwareFeed.path,
        ])
        #expect(rejectArmHardware.status != 0)
        #expect(rejectArmHardware.error.contains("不得包含硬件要求"))
        #expect(try env.consumeLog().isEmpty)

        let rejectArmZip = try await env.runAppcast([
            "--arch", "x86_64",
            "--app", x86App.path,
            "--output-dir", guardedOut.path,
            armZipFeed.path,
        ])
        #expect(rejectArmZip.status != 0)
        #expect(rejectArmZip.error.contains("包含非 x86_64 产物"))
        #expect(rejectArmZip.error.contains("Spooky-1.7.0-arm64.zip"))
        #expect(try env.consumeLog().isEmpty)

        // 无架构后缀且无 hardwareRequirements 的旧版 Apple Silicon 清单不得进入 x86_64 轨道。
        let rejectLegacyForX86 = try await env.runAppcast([
            "--arch", "x86_64",
            "--app", x86App.path,
            "--output-dir", guardedOut.path,
            legacyArm64Feed.path,
        ])
        #expect(rejectLegacyForX86.status != 0)
        #expect(rejectLegacyForX86.error.contains("包含非 x86_64 产物"))
        #expect(rejectLegacyForX86.error.contains("Spooky-1.7.0.zip"))
        #expect(try env.consumeLog().isEmpty)

        try await verifyExtraX86InvalidPreviousFeeds(in: env, x86App: x86App, guardedOut: guardedOut)
    }

    /// 核对 `arm64` 轨道拒绝 `x86_64` 产物、非 `arm64` 硬件要求以及未知后缀安装包的上一份清单。
    private func verifyCrossArchitectureFeedsForArm64(
        in env: AppcastStubEnv,
        arm64App: URL,
        guardedOut: URL
    ) async throws {
        let x86ZipFeed = try env.writePreviousFeed(
            named: "x86-zip.xml",
            downloadFile: "Spooky-1.7.0-x86_64.zip",
            hardwareRequirement: nil
        )
        let armWithX86HardwareFeed = try env.writePreviousFeed(
            named: "arm-with-x86-hw.xml",
            downloadFile: "Spooky-1.7.0.zip",
            hardwareRequirement: "x86_64"
        )
        let unknownSuffixFeed = try env.writePreviousFeed(
            named: "unknown-suffix.xml",
            downloadFile: "Spooky-1.7.0-universal.zip",
            hardwareRequirement: nil
        )

        let rejectX86Zip = try await env.runAppcast([
            "--arch", "arm64",
            "--app", arm64App.path,
            "--output-dir", guardedOut.path,
            x86ZipFeed.path,
        ])
        #expect(rejectX86Zip.status != 0)
        #expect(rejectX86Zip.error.contains("包含非 arm64 产物"))
        #expect(rejectX86Zip.error.contains("Spooky-1.7.0-x86_64.zip"))

        let rejectX86HardwareForArm = try await env.runAppcast([
            "--arch", "arm64",
            "--app", arm64App.path,
            "--output-dir", guardedOut.path,
            armWithX86HardwareFeed.path,
        ])
        #expect(rejectX86HardwareForArm.status != 0)
        #expect(rejectX86HardwareForArm.error.contains("包含非 arm64 硬件要求"))
        #expect(rejectX86HardwareForArm.error.contains("x86_64"))

        let rejectUnknownSuffixForArm = try await env.runAppcast([
            "--arch", "arm64",
            "--app", arm64App.path,
            "--output-dir", guardedOut.path,
            unknownSuffixFeed.path,
        ])
        #expect(rejectUnknownSuffixForArm.status != 0)
        #expect(rejectUnknownSuffixForArm.error.contains("包含非 arm64 产物"))
        #expect(rejectUnknownSuffixForArm.error.contains("Spooky-1.7.0-universal.zip"))
        #expect(try env.consumeLog().isEmpty)

        try await verifyExtraArmInvalidPreviousFeeds(in: env, arm64App: arm64App, guardedOut: guardedOut)
    }

    /// 核对 `appcast.sh` 与 `bundle.sh` 拒绝非法 `--arch`、缺值选项、未知选项与多余位置参数。
    private func verifyInvalidScriptArguments(in env: AppcastStubEnv) async throws {
        let invalidAppcastArch = try await env.runAppcast(["--arch", "universal"])
        #expect(invalidAppcastArch.status != 0)
        #expect(invalidAppcastArch.error.contains("不支持的 --arch 值"))

        let missingAppcastArch = try await env.runAppcast(["--arch"])
        #expect(missingAppcastArch.status != 0)
        #expect(missingAppcastArch.error.contains("--arch 需要指定 arm64、x86_64 或 native"))

        let extraPositional = try await env.runAppcast(["first.xml", "second.xml"])
        #expect(extraPositional.status != 0)
        #expect(extraPositional.error.contains("用法：scripts/release/appcast.sh"))

        let invalidBundleArch = try await env.runBundle(["--arch", "universal"])
        #expect(invalidBundleArch.status != 0)
        #expect(invalidBundleArch.error.contains("不支持的 --arch 值"))

        let missingBundleArch = try await env.runBundle(["--arch"])
        #expect(missingBundleArch.status != 0)
        #expect(missingBundleArch.error.contains("--arch 需要指定 arm64、x86_64 或 native"))

        let missingOutputDir = try await env.runBundle(["--output-dir"])
        #expect(missingOutputDir.status != 0)
        #expect(missingOutputDir.error.contains("--output-dir 需要指定输出目录"))

        let unknownBundleFlag = try await env.runBundle(["--unknown"])
        #expect(unknownBundleFlag.status != 0)
        #expect(unknownBundleFlag.error.contains("未知参数 --unknown"))
    }
}
