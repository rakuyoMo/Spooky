import Darwin
import Foundation
import Synchronization
import Testing

// MARK: - AppcastScriptTests + Path & Failure Validation

extension AppcastScriptTests {
    /// 核对 `appcast.sh` 与 `bundle.sh` 均按未折叠路径逐段拦截 `<普通文件>/..`、`<普通文件>/sub`、
    /// `<不存在目录>/..`、`<不存在目录>/../sub` 与悬空软链路径。
    func verifyUnfoldedOutputDirectoryGuards(in env: AppcastStubEnv, appURL: URL) async throws {
        let regularFile = env.workRoot.appending(path: "not-a-directory.txt")
        try Data("do-not-delete\n".utf8).write(to: regularFile)

        let danglingLink = env.workRoot.appending(path: "dangling-out-link")
        try FileManager.default.createSymbolicLink(
            atPath: danglingLink.path,
            withDestinationPath: env.workRoot.appending(path: "missing-link-target").path
        )

        let nonexistentBase = env.workRoot.appending(path: "does-not-exist-dir").path

        let invalidOutputPaths: [(label: String, path: String)] = [
            ("regular-file", regularFile.path),
            ("regular-file-dotdot", "\(regularFile.path)/.."),
            ("regular-file-sub", "\(regularFile.path)/sub"),
            ("nonexistent-dotdot", "\(nonexistentBase)/.."),
            ("nonexistent-dotdot-sub", "\(nonexistentBase)/../sub"),
            ("dangling-symlink", danglingLink.path),
            ("dangling-symlink-sub", "\(danglingLink.path)/sub"),
            ("dangling-symlink-dotdot", "\(danglingLink.path)/.."),
        ]

        for (label, invalidPath) in invalidOutputPaths {
            let appcastResult = try await env.runAppcast([
                "--arch", "arm64",
                "--app", appURL.path,
                "--output-dir", invalidPath,
            ])
            #expect(appcastResult.status != 0, "appcast.sh 应拒绝非法输出目录 \(label): \(invalidPath)")
            #expect(
                try env.consumeLog().isEmpty,
                "appcast.sh 应在入口门禁拦截 \(label)，不应调用 generate_appcast"
            )

            let bundleResult = try await env.runBundle([
                "--arch", "arm64",
                "--output-dir", invalidPath,
            ])
            #expect(bundleResult.status != 0, "bundle.sh 应拒绝非法输出目录 \(label): \(invalidPath)")
            #expect(
                bundleResult.error.contains("输出目录"),
                "bundle.sh 应在入口门禁拒绝 \(label)，实际 stderr：\(bundleResult.error)"
            )
        }

        // 确认原始普通文件与不存在目录未被误改或意外创建。
        #expect(FileManager.default.fileExists(atPath: regularFile.path))
        #expect(try String(contentsOf: regularFile, encoding: .utf8) == "do-not-delete\n")
        #expect(!FileManager.default.fileExists(atPath: nonexistentBase))
    }

    /// 核对目标压缩包 / 清单位置已是目录，或 `previous_feed` 与目标压缩包路径重叠时在入口即拒绝。
    func verifyOutputTargetCollisions(in env: AppcastStubEnv, appURL: URL) async throws {
        // 目标压缩包位置已是目录。
        let archiveDirOut = env.workRoot.appending(path: "out/archive-is-dir", directoryHint: .isDirectory)
        let archiveCollisionDir = archiveDirOut.appending(path: "Spooky-1.8.0-arm64.zip", directoryHint: .isDirectory)
        let archiveSentinel = archiveCollisionDir.appending(path: "keep.txt")
        try FileManager.default.createDirectory(at: archiveCollisionDir, withIntermediateDirectories: true)
        try Data("dir-keep\n".utf8).write(to: archiveSentinel)

        let rejectArchiveDir = try await env.runAppcast([
            "--arch", "arm64",
            "--app", appURL.path,
            "--output-dir", archiveDirOut.path,
        ])
        #expect(rejectArchiveDir.status != 0)
        #expect(rejectArchiveDir.error.contains("已存在且为目录"))
        #expect(try env.consumeLog().isEmpty)
        #expect(try String(contentsOf: archiveSentinel, encoding: .utf8) == "dir-keep\n")

        // 目标更新清单位置已是目录。
        let feedDirOut = env.workRoot.appending(path: "out/feed-is-dir", directoryHint: .isDirectory)
        let feedCollisionDir = feedDirOut.appending(path: "appcast.xml", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: feedCollisionDir, withIntermediateDirectories: true)

        let rejectFeedDir = try await env.runAppcast([
            "--arch", "arm64",
            "--app", appURL.path,
            "--output-dir", feedDirOut.path,
        ])
        #expect(rejectFeedDir.status != 0)
        #expect(rejectFeedDir.error.contains("已存在且为目录"))
        #expect(try env.consumeLog().isEmpty)

        // previous_feed 与目标压缩包路径重叠。
        let overlapOut = env.workRoot.appending(path: "out/prev-overlaps-archive", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: overlapOut, withIntermediateDirectories: true)

        let validPrevious = try env.writePreviousFeed(
            named: "overlap-source.xml",
            downloadFile: "Spooky-1.7.0-arm64.zip",
            hardwareRequirement: "arm64"
        )
        let overlappingArchiveFeed = overlapOut.appending(path: "Spooky-1.8.0-arm64.zip")
        try FileManager.default.copyItem(at: validPrevious, to: overlappingArchiveFeed)
        let originalBytes = try Data(contentsOf: overlappingArchiveFeed)

        let rejectOverlap = try await env.runAppcast([
            "--arch", "arm64",
            "--app", appURL.path,
            "--output-dir", overlapOut.path,
            overlappingArchiveFeed.path,
        ])
        #expect(rejectOverlap.status != 0)
        #expect(rejectOverlap.error.contains("与目标压缩包路径重叠"))
        #expect(try env.consumeLog().isEmpty)
        #expect(try Data(contentsOf: overlappingArchiveFeed) == originalBytes)

        try await verifyCaseInsensitivePathOverlaps(in: env, appURL: appURL)
    }

    /// 核对在大小写不敏感卷上，按文件系统身份（`st_dev`, `st_ino`）拦截大小写别名输出目录与 `previous_feed` 重叠。
    func verifyCaseInsensitivePathOverlaps(in env: AppcastStubEnv, appURL: URL) async throws {
        let lowerAppAlias = appURL.deletingLastPathComponent().appending(path: "spooky.app")

        // 仅在临时目录所在卷大小写不敏感（如默认 macOS APFS）时验证大小写别名路径。
        guard FileManager.default.fileExists(atPath: lowerAppAlias.path) else {
            return
        }

        let upperAppAlias = appURL.deletingLastPathComponent().appending(path: "SPOOKY.APP")
        let appInfoPlist = appURL.appending(path: "Contents/Info.plist")
        let originalPlistData = try Data(contentsOf: appInfoPlist)

        let overlappingOutputAliases: [(label: String, path: String)] = [
            ("lowercase-app-dir", lowerAppAlias.path),
            ("uppercase-app-dir", upperAppAlias.path),
            ("lowercase-app-missing-sub", lowerAppAlias.appending(path: "updates").path),
            ("lowercase-app-nested-sub", lowerAppAlias.appending(path: "Contents/nested/updates").path),
        ]

        _ = try env.consumeLog()

        for (label, aliasPath) in overlappingOutputAliases {
            let result = try await env.runAppcast([
                "--arch", "arm64",
                "--app", appURL.path,
                "--output-dir", aliasPath,
            ])
            #expect(result.status != 0, "大小写别名输出目录 \(label) 应被入口门禁拒绝：\(aliasPath)")
            #expect(
                result.error.contains("不得与 App 目录"),
                "大小写别名输出目录 \(label) 应报与 App 目录重叠，实际 stderr：\(result.error)"
            )
            #expect(
                try env.consumeLog().isEmpty,
                "大小写别名输出目录 \(label) 应在入口门禁拦截，不应调用 generate_appcast"
            )
            #expect(try Data(contentsOf: appInfoPlist) == originalPlistData)
        }

        // 输出目录已有大小写别名文件作为 previous_feed 时，应按 inode 识别其与目标压缩包重叠。
        let betaApp = try env.makeApp(
            name: "case-alias-previous-beta",
            arch: "arm64",
            version: "1.8.0-beta.1",
            build: "25",
            feedURL: "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast.xml"
        )
        let aliasOut = env.workRoot.appending(path: "out/prev-case-alias-overlap", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: aliasOut, withIntermediateDirectories: true)

        let validPrevious = try env.writePreviousFeed(
            named: "case-alias-overlap-source.xml",
            downloadFile: "Spooky-1.7.0-arm64.zip",
            hardwareRequirement: "arm64"
        )
        let lowerCaseArchiveAlias = aliasOut.appending(path: "spooky-1.8.0-beta.1-arm64.zip")
        try FileManager.default.copyItem(at: validPrevious, to: lowerCaseArchiveAlias)
        let originalAliasBytes = try Data(contentsOf: lowerCaseArchiveAlias)

        let rejectAliasOverlap = try await env.runAppcast([
            "--arch", "arm64",
            "--app", betaApp.path,
            "--output-dir", aliasOut.path,
            lowerCaseArchiveAlias.path,
        ])
        #expect(rejectAliasOverlap.status != 0, "大小写别名 previous_feed 应被入口门禁拒绝")
        #expect(
            rejectAliasOverlap.error.contains("与目标压缩包路径重叠"),
            "大小写别名 previous_feed 应报与目标压缩包路径重叠，实际 stderr：\(rejectAliasOverlap.error)"
        )
        #expect(try env.consumeLog().isEmpty)
        #expect(try Data(contentsOf: lowerCaseArchiveAlias) == originalAliasBytes)
    }

    /// 核对 `compose-appcast`、`sign_update` 中途失败及 `SIGTERM` 中断时均不污染输出目录原有文件与就地 `previous_feed`，
    /// 且不残留暂存目录与同目录 `.tmp.` 文件。
    func verifyMidflightFailureAndSigtermPreserveOutputDirectory(in env: AppcastStubEnv) async throws {
        let outDir = env.workRoot.appending(path: "out/midflight", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: outDir, withIntermediateDirectories: true)

        let inPlaceFeedSource = try env.writePreviousFeed(
            named: "midflight-in-place.xml",
            downloadFile: "Spooky-1.7.0-arm64.zip",
            hardwareRequirement: "arm64"
        )
        let inPlaceFeed = outDir.appending(path: "appcast.xml")
        try FileManager.default.copyItem(at: inPlaceFeedSource, to: inPlaceFeed)

        let existingMissingNotesZip = outDir.appending(path: "Spooky-1.9.0-beta.1-arm64.zip")
        let existingBetaZip = outDir.appending(path: "Spooky-1.8.0-beta.1-arm64.zip")
        let sentinel = outDir.appending(path: "sentinel.txt")

        try Data("old-1.9.0-zip\n".utf8).write(to: existingMissingNotesZip)
        try Data("old-1.8.0-zip\n".utf8).write(to: existingBetaZip)
        try Data("midflight-sentinel\n".utf8).write(to: sentinel)

        let originalFeedBytes = try Data(contentsOf: inPlaceFeed)
        let originalMissingNotesZipBytes = try Data(contentsOf: existingMissingNotesZip)
        let originalBetaZipBytes = try Data(contentsOf: existingBetaZip)
        let originalSentinelBytes = try Data(contentsOf: sentinel)

        let missingNotesFixture = MidflightFixture(
            outDir: outDir,
            inPlaceFeed: inPlaceFeed,
            existingZip: existingMissingNotesZip,
            sentinel: sentinel,
            originalFeedBytes: originalFeedBytes,
            originalZipBytes: originalMissingNotesZipBytes,
            originalSentinelBytes: originalSentinelBytes
        )
        let betaFixture = MidflightFixture(
            outDir: outDir,
            inPlaceFeed: inPlaceFeed,
            existingZip: existingBetaZip,
            sentinel: sentinel,
            originalFeedBytes: originalFeedBytes,
            originalZipBytes: originalBetaZipBytes,
            originalSentinelBytes: originalSentinelBytes
        )

        try await verifyComposeMidflightFailure(in: env, fixture: missingNotesFixture)
        try await verifySignFailureAndSigterm(in: env, fixture: betaFixture)
        try await verifyGatedEarlyExitDoesNotDeadlock(in: env)
        try await verifyGatedCancellationWaitsForProcessExit(in: env)
        try await verifyCommitRollbackWhenFeedReplaceFails(in: env)
    }

    /// 核对 `x86_64` 入口门禁拒绝任意硬件要求、百分号编码 URL 与多 `<channel>` 跨架构污染。
    func verifyExtraX86InvalidPreviousFeeds(
        in env: AppcastStubEnv,
        x86App: URL,
        guardedOut: URL
    ) async throws {
        let extraX86InvalidFeeds: [(name: String, xml: String)] = [
            // 非法与空硬件要求标签。
            (
                "x86-hw-arm64e.xml",
                rawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-x86_64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements>arm64e</sparkle:hardwareRequirements>"
                )
            ),
            (
                "x86-hw-comma.xml",
                rawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-x86_64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements>,</sparkle:hardwareRequirements>"
                )
            ),
            (
                "x86-hw-empty.xml",
                rawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-x86_64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements/>"
                )
            ),

            // 声明自身架构的硬件要求、百分号编码 URL 与多 channel 跨架构污染。
            (
                "x86-hw-self.xml",
                rawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-x86_64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements>x86_64</sparkle:hardwareRequirements>"
                )
            ),
            (
                "x86-percent-encoded.xml",
                rawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-x86_64%2Ezip",
                    hardwareTag: nil
                )
            ),
            (
                "x86-second-channel-cross-arch.xml",
                secondChannelCrossArchFeed()
            ),

            // 空 channel、第 2 个 channel 为空与非整数构建号。
            (
                "x86-empty-channel.xml",
                emptyChannelFeed()
            ),
            (
                "x86-second-channel-empty.xml",
                secondChannelEmptyFeed(downloadFile: "Spooky-1.7.0-x86_64.zip")
            ),
            (
                "x86-non-integer-version.xml",
                nonIntegerVersionFeed(downloadFile: "Spooky-1.7.0-x86_64.zip")
            ),
        ]

        for (name, xml) in extraX86InvalidFeeds {
            let feedURL = try env.writeRawPreviousFeed(named: name, content: xml)
            let result = try await env.runAppcast([
                "--arch", "x86_64",
                "--app", x86App.path,
                "--output-dir", guardedOut.path,
                feedURL.path,
            ])
            #expect(result.status != 0, "x86_64 入口门禁应拒绝 \(name)")
            #expect(
                try env.consumeLog().isEmpty,
                "x86_64 入口门禁应在归档前拒绝 \(name)，不应调用 generate_appcast"
            )
        }
    }

    /// 核对 `arm64` 入口门禁拒绝空硬件标签、空逗号段、含子节点截断、百分号编码 URL 与畸形 XML。
    func verifyExtraArmInvalidPreviousFeeds(
        in env: AppcastStubEnv,
        arm64App: URL,
        guardedOut: URL
    ) async throws {
        let extraArmInvalidFeeds: [(name: String, xml: String)] = [
            // 空标签、空逗号段与含子元素截断的硬件要求。
            (
                "arm-hw-empty.xml",
                rawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-arm64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements/>"
                )
            ),
            (
                "arm-hw-trailing-comma.xml",
                rawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-arm64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements>arm64,</sparkle:hardwareRequirements>"
                )
            ),
            (
                "arm-hw-child-element.xml",
                rawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-arm64.zip",
                    hardwareTag: "<sparkle:hardwareRequirements>arm64<x/>x86_64</sparkle:hardwareRequirements>"
                )
            ),

            // 百分号编码 URL、空 channel、第 2 个 channel 为空、非法通道与畸形 XML。
            (
                "arm-percent-encoded.xml",
                rawSingleItemFeed(
                    downloadFile: "Spooky-1.7.0-arm64%2Ezip",
                    hardwareTag: "<sparkle:hardwareRequirements>arm64</sparkle:hardwareRequirements>"
                )
            ),
            (
                "arm-empty-channel.xml",
                emptyChannelFeed()
            ),
            (
                "arm-second-channel-empty.xml",
                secondChannelEmptyFeed(downloadFile: "Spooky-1.7.0-arm64.zip")
            ),
            (
                "arm-invalid-channel.xml",
                invalidChannelFeed(downloadFile: "Spooky-1.7.0-arm64.zip")
            ),
            (
                "arm-malformed.xml",
                "<rss><channel><item><title>broken"
            ),
        ]

        for (name, xml) in extraArmInvalidFeeds {
            let feedURL = try env.writeRawPreviousFeed(named: name, content: xml)
            let result = try await env.runAppcast([
                "--arch", "arm64",
                "--app", arm64App.path,
                "--output-dir", guardedOut.path,
                feedURL.path,
            ])
            #expect(result.status != 0, "arm64 入口门禁应拒绝 \(name)")
            #expect(
                try env.consumeLog().isEmpty,
                "arm64 入口门禁应在归档前拒绝 \(name)，不应调用 generate_appcast"
            )
        }
    }

    /// 读取路径的 POSIX 权限位（低 9 位）。
    func posixPermissions(atPath path: String) throws -> Int {
        let attributes = try FileManager.default.attributesOfItem(atPath: path)
        let permissions = try #require(attributes[.posixPermissions] as? Int)
        return permissions & 0o777
    }

    /// 检查目录内是否不存在任何 `.tmp.` 或 `.bak.` 临时落盘残留文件。
    func hasNoTempArtifacts(in directory: URL) throws -> Bool {
        let entries = try FileManager.default.contentsOfDirectory(atPath: directory.path)
        return !entries.contains { $0.contains(".tmp.") || $0.contains(".bak.") }
    }
}

// MARK: - Private Helpers

extension AppcastScriptTests {
    /// 中途失败与信号中断测试共用的输出目录基线快照。
    private struct MidflightFixture {
        /// 目标输出目录。
        let outDir: URL

        /// 就地作为 `previous_feed` 的旧更新清单路径。
        let inPlaceFeed: URL

        /// 预先存在于输出目录的旧安装包路径。
        let existingZip: URL

        /// 旁路哨兵文件路径。
        let sentinel: URL

        /// 就地清单原始字节。
        let originalFeedBytes: Data

        /// 旧安装包原始字节。
        let originalZipBytes: Data

        /// 哨兵文件原始字节。
        let originalSentinelBytes: Data
    }

    /// 核对 `compose-appcast` 缺失更新说明中途失败时，不破坏输出目录原有文件与就地 `previous_feed`。
    private func verifyComposeMidflightFailure(in env: AppcastStubEnv, fixture: MidflightFixture) async throws {
        let missingNotesApp = try env.makeApp(
            name: "midflight-missing-notes",
            arch: "arm64",
            version: "1.9.0-beta.1",
            build: "26",
            feedURL: "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast.xml"
        )
        _ = try env.consumeLog()

        let composeFailure = try await env.runAppcast([
            "--arch", "arm64",
            "--app", missingNotesApp.path,
            "--output-dir", fixture.outDir.path,
            fixture.inPlaceFeed.path,
        ])
        #expect(composeFailure.status != 0)

        let composeLog = try env.consumeLog()
        #expect(composeLog.contains("generate_appcast"))
        #expect(!composeLog.contains("sign_update"))
        #expect(try Data(contentsOf: fixture.inPlaceFeed) == fixture.originalFeedBytes)
        #expect(try Data(contentsOf: fixture.existingZip) == fixture.originalZipBytes)
        #expect(try Data(contentsOf: fixture.sentinel) == fixture.originalSentinelBytes)
        #expect(try hasNoTempArtifacts(in: fixture.outDir))
    }

    /// 核对 `sign_update` 失败退出与 `SIGTERM` 信号中断时均保留原有文件并彻底清理暂存与临时文件。
    private func verifySignFailureAndSigterm(in env: AppcastStubEnv, fixture: MidflightFixture) async throws {
        let validBetaApp = try env.makeApp(
            name: "midflight-sign-fail",
            arch: "arm64",
            version: "1.8.0-beta.1",
            build: "25",
            feedURL: "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast.xml"
        )

        // 故障点 1：sign_update 失败退出。
        let signFailure = try await env.runAppcast(
            [
                "--arch", "arm64",
                "--app", validBetaApp.path,
                "--output-dir", fixture.outDir.path,
                fixture.inPlaceFeed.path,
            ],
            extraEnvironment: ["STUB_SIGN_UPDATE_FAIL": "1"]
        )
        #expect(signFailure.status != 0)

        let signLog = try env.consumeLog()
        #expect(signLog.contains("sign_update"))
        #expect(try Data(contentsOf: fixture.inPlaceFeed) == fixture.originalFeedBytes)
        #expect(try Data(contentsOf: fixture.existingZip) == fixture.originalZipBytes)
        #expect(try Data(contentsOf: fixture.sentinel) == fixture.originalSentinelBytes)
        #expect(try hasNoTempArtifacts(in: fixture.outDir))

        // 故障点 2：sign_update 执行期间收到 SIGTERM，应经 TERM trap 清理暂存目录并以 143 退出且不落盘。
        let sigtermOutcome = try await env.runAppcastPausingAtSignUpdate([
            "--arch", "arm64",
            "--app", validBetaApp.path,
            "--output-dir", fixture.outDir.path,
            fixture.inPlaceFeed.path,
        ]) { processID in
            kill(processID, SIGTERM)
        }
        #expect(sigtermOutcome.arrivedAtSignUpdate)
        #expect(
            sigtermOutcome.status == 143,
            "收到 SIGTERM 后应经信号 trap 清理并以 143 退出，实际为 \(sigtermOutcome.status)"
        )
        #expect(sigtermOutcome.stagingDirectoryPath != nil)
        #expect(!sigtermOutcome.stagingStillExists, "SIGTERM 清理后不得残留暂存目录")
        #expect(try Data(contentsOf: fixture.inPlaceFeed) == fixture.originalFeedBytes)
        #expect(try Data(contentsOf: fixture.existingZip) == fixture.originalZipBytes)
        #expect(try Data(contentsOf: fixture.sentinel) == fixture.originalSentinelBytes)
        #expect(try hasNoTempArtifacts(in: fixture.outDir))
    }

    /// 核对配置了 `ProcessGate` 时，若 `appcast.sh` 因前置参数错误提前退出，等待流程立即返回非零退出码而不死锁。
    private func verifyGatedEarlyExitDoesNotDeadlock(in env: AppcastStubEnv) async throws {
        let arrivalInvoked = Mutex(false)

        let earlyExit = try await env.runAppcastPausingAtSignUpdate(["--arch", "universal"]) { _ in
            arrivalInvoked.withLock { $0 = true }
        }

        #expect(earlyExit.status != 0)
        #expect(earlyExit.error.contains("不支持的 --arch 值"))
        #expect(!earlyExit.arrivedAtSignUpdate)
        #expect(!arrivalInvoked.withLock { $0 })
    }

    /// 核对最终双文件替换阶段中第 1 次替换压缩包成功而第 2 次替换清单失败（目标变为非空目录 `EISDIR`）时，
    /// 能分别原子回滚旧压缩包内容或清理孤立新建压缩包，且不残留临时与备份文件。
    private func verifyCommitRollbackWhenFeedReplaceFails(in env: AppcastStubEnv) async throws {
        let stableApp = try env.makeApp(
            name: "commit-rollback-stable",
            arch: "arm64",
            version: "1.8.0",
            build: "24",
            feedURL: "https://github.com/rakuyoMo/Spooky/releases/latest/download/appcast.xml"
        )

        // 场景 1：输出目录原本已有旧版压缩包，第 2 次替换清单失败后必须完整恢复旧压缩包内容。
        let existingOut = env.workRoot.appending(path: "out/commit-rollback-existing", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: existingOut, withIntermediateDirectories: true)

        let legacyArchive = existingOut.appending(path: "Spooky-1.8.0-arm64.zip")
        let existingFeed = existingOut.appending(path: "appcast.xml")
        let legacyArchiveBytes = Data("legacy-archive-bytes".utf8)
        try legacyArchiveBytes.write(to: legacyArchive)
        try Data("placeholder-feed\n".utf8).write(to: existingFeed)

        let existingOutcome = try await env.runAppcastPausingAtSignUpdate([
            "--arch", "arm64",
            "--app", stableApp.path,
            "--output-dir", existingOut.path,
        ]) { _ in
            try replaceFeedFileWithNonEmptyDirectory(at: existingFeed)
        }

        #expect(existingOutcome.arrivedAtSignUpdate)
        #expect(existingOutcome.status != 0)
        #expect(!existingOutcome.stagingStillExists)
        #expect(FileManager.default.fileExists(atPath: legacyArchive.path))
        #expect(
            try Data(contentsOf: legacyArchive) == legacyArchiveBytes,
            "第 2 次替换清单失败后应回滚恢复原有旧压缩包内容"
        )
        #expect(
            try FileManager.default.contentsOfDirectory(atPath: existingFeed.path) == ["blocker"],
            "第 2 次替换遇目录时不得将临时清单文件静默移入目录内部"
        )
        #expect(
            try String(contentsOf: existingFeed.appending(path: "blocker/keep.txt"), encoding: .utf8) == "block\n"
        )
        #expect(try hasNoTempArtifacts(in: existingOut))

        // 场景 2：输出目录原本不存在目标压缩包，第 2 次替换清单失败后必须清理新建的孤立压缩包。
        let freshOut = env.workRoot.appending(path: "out/commit-rollback-fresh", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: freshOut, withIntermediateDirectories: true)

        let freshArchive = freshOut.appending(path: "Spooky-1.8.0-arm64.zip")
        let freshFeed = freshOut.appending(path: "appcast.xml")
        try Data("placeholder-feed\n".utf8).write(to: freshFeed)

        let freshOutcome = try await env.runAppcastPausingAtSignUpdate([
            "--arch", "arm64",
            "--app", stableApp.path,
            "--output-dir", freshOut.path,
        ]) { _ in
            try replaceFeedFileWithNonEmptyDirectory(at: freshFeed)
        }

        #expect(freshOutcome.arrivedAtSignUpdate)
        #expect(freshOutcome.status != 0)
        #expect(!freshOutcome.stagingStillExists)
        #expect(
            !FileManager.default.fileExists(atPath: freshArchive.path),
            "原本不存在压缩包时，第 2 次替换清单失败后不得留下孤立新压缩包"
        )
        #expect(
            try FileManager.default.contentsOfDirectory(atPath: freshFeed.path) == ["blocker"],
            "第 2 次替换遇目录时不得将临时清单文件静默移入目录内部"
        )
        #expect(
            try String(contentsOf: freshFeed.appending(path: "blocker/keep.txt"), encoding: .utf8) == "block\n"
        )
        #expect(try hasNoTempArtifacts(in: freshOut))
    }

    /// 在 `sign_update` 暂停窗口将已通过入口门禁的普通清单文件替换为非空目录，确定性触发第 2 次 `os.replace` 的 `EISDIR` 失败。
    private func replaceFeedFileWithNonEmptyDirectory(at feedURL: URL) throws {
        try FileManager.default.removeItem(at: feedURL)

        let blockerDir = feedURL.appending(path: "blocker", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: blockerDir, withIntermediateDirectories: true)
        try Data("block\n".utf8).write(to: blockerDir.appending(path: "keep.txt"))
    }

    /// 构造单条目原始 XML 文本，允许直接嵌入空标签或带子节点的 `hardwareRequirements` 片段。
    private func rawSingleItemFeed(downloadFile: String, hardwareTag: String?) -> String {
        let requirementLine = hardwareTag.map { "            \($0)\n" } ?? ""

        return """
            <?xml version="1.0" standalone="yes"?>
            <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
                <channel>
                    <title>Spooky</title>
                    <item>
                        <title>1.7.0</title>
                        <sparkle:version>23</sparkle:version>
                        <sparkle:shortVersionString>1.7.0</sparkle:shortVersionString>
            \(requirementLine)            <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.7.0/\(
            downloadFile
            )" length="100" type="application/octet-stream" sparkle:edSignature="c3RhYmxl"></enclosure>
                    </item>
                </channel>
            </rss>
            """
    }

    /// 构造第 1 个 `<channel>` 合法而第 2 个 `<channel>` 含 `arm64` 跨架构条目的 XML 文本。
    private func secondChannelCrossArchFeed() -> String {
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
                <title>Spooky Extra</title>
                <item>
                    <title>1.6.0</title>
                    <sparkle:version>22</sparkle:version>
                    <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.6.0/Spooky-1.6.0-arm64.zip" length="100" type="application/octet-stream" sparkle:edSignature="c3RhYmxl"></enclosure>
                </item>
            </channel>
        </rss>
        """
    }

    /// 构造不含任何 `<item>` 的空 `<channel>` 清单。
    private func emptyChannelFeed() -> String {
        """
        <?xml version="1.0" standalone="yes"?>
        <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
            <channel>
                <title>Spooky</title>
            </channel>
        </rss>
        """
    }

    /// 构造第 1 个 `<channel>` 合法而第 2 个 `<channel>` 为空的清单。
    private func secondChannelEmptyFeed(downloadFile: String) -> String {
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
                <title>Spooky Empty</title>
            </channel>
        </rss>
        """
    }

    /// 构造包含非整数 `sparkle:version` 的清单。
    private func nonIntegerVersionFeed(downloadFile: String) -> String {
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

    /// 构造包含非法 `sparkle:channel` 的清单。
    private func invalidChannelFeed(downloadFile: String) -> String {
        """
        <?xml version="1.0" standalone="yes"?>
        <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
            <channel>
                <title>Spooky</title>
                <item>
                    <title>1.7.0</title>
                    <sparkle:channel>nightly</sparkle:channel>
                    <sparkle:version>23</sparkle:version>
                    <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.7.0/\(
                        downloadFile
                    )" length="100" type="application/octet-stream" sparkle:edSignature="c3RhYmxl"></enclosure>
                </item>
            </channel>
        </rss>
        """
    }
}
