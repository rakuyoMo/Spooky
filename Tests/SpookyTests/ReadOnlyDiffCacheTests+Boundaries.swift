import AppKit
import Foundation
import SpookyDomain
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Mode Upgrade, Failure Isolation & Image Cache

extension ReadOnlyDiffCacheTests {
    /// 切换 `.unified` ↔ `.sideBySide` 时复用同一条缓存中的 `syntax` 与 `entireFile`，仅增量补齐另一侧明细，
    /// 不重跑底层语法加载；同时 Tab 宽度与不可见字符变化不失效缓存并立即按新 `TextStyle` 重绘。
    @Test("视图模式切换零重读增量补齐且样式变化不失效缓存")
    func modeSwitchIncrementalUpgradeAndStyleRedrawWithoutInvalidation() async throws {
        let (defaults, defaultsDirectory) = try Self.makeIsolatedDefaults([
            TextPreferences.syntaxColoringKey: true,
            TextPreferences.diffSyntaxColoringKey: true,
            TextPreferences.tabWidthKey: 4,
            TextPreferences.showsInvisiblesKey: false,
            DiffViewMode.preferenceKey: DiffViewMode.unified.rawValue,
        ])
        defer { try? FileManager.default.removeItem(at: defaultsDirectory) }

        let diff = try Self.makeSampleDiff(oldLine: "let old = 0", newLine: "let\tnew = 1")
        let result = CommitDiff(byteCount: 64, diff: diff, onlyWhitespaceChanges: false)
        let counter = InvocationCounter()
        let source = CommitFileDiffSource(
            commit: "commit-mode",
            file: CommitFileChange(path: "Mode.swift", originalPath: nil, status: "M", additions: 1, deletions: 1),
            fullDiffLoader: { _, _ in
                counter.increment()
                return result
            },
            imageLoader: { _ in .init(old: nil, new: nil) }
        )

        let cache = ReadOnlyDiffCache()
        let settings = AppSettingsStore(settings: EngineSettingsStore(persistence: InMemoryPersistence()))
        let helper = DiffHeaderTests()
        let host = NSHostingView(
            rootView: ReadOnlyFileDiffView(result: result, source: source) { }
                .defaultAppStorage(defaults)
                .environment(\.appSettings, settings)
                .environment(\.readOnlyDiffCache, cache)
        )
        host.frame = NSRect(x: 0, y: 0, width: 720, height: 500)
        host.layoutSubtreeIfNeeded()

        await Self.waitForAddedColor("keyword", in: host)
        #expect(counter.calls == 1)

        let key = Self.makeRenderingKey(
            commit: source.commit,
            path: source.file.path,
            patchDigest: result.contentDigest,
            syntaxEnabled: true,
            warningKilobytes: settings.diffWarningKilobytes
        )
        let unifiedCached = try #require(cache.rendering(for: key))
        #expect(unifiedCached.hasDetails(for: .unified))
        #expect(!unifiedCached.hasDetails(for: .sideBySide))

        // 切换 Tab 宽度与不可见字符：缓存保持命中且正文立即按新 `TextStyle` 重绘。
        defaults.set(8, forKey: TextPreferences.tabWidthKey)
        defaults.set(true, forKey: TextPreferences.showsInvisiblesKey)

        await until {
            host.layoutSubtreeIfNeeded()
            guard let style = helper.descendants(DiffHunkTextContainer.self, in: host).first?.style else {
                return false
            }

            return style.tabWidth == 8 && style.showsInvisibles
        }

        // 切换至两栏模式：复用已有 syntax 与 entireFile，增量补齐 fragments 且跳过二次加载。
        defaults.set(DiffViewMode.sideBySide.rawValue, forKey: DiffViewMode.preferenceKey)

        await until {
            host.layoutSubtreeIfNeeded()
            return cache.rendering(for: key)?.hasDetails(for: .sideBySide) ?? false
        }

        let upgradedCached = try #require(cache.rendering(for: key))
        #expect(counter.calls == 1)
        #expect(cache.renderingCount == 1)
        #expect(upgradedCached.hasDetails(for: .unified))
        #expect(upgradedCached.hasDetails(for: .sideBySide))
        #expect(upgradedCached.syntax == unifiedCached.syntax)
        #expect(upgradedCached.entireFile === unifiedCached.entireFile)
    }

    /// 失败的加载器（含随后切换视图模式）与纯文本正常完成的缓存边界互不混淆。
    @Test("失败任务与模式切换不入缓存且纯文本完成态正常入缓存")
    func failedRenderingExcludedAndPlainTextCached() async throws {
        let (defaults, defaultsDirectory) = try Self.makeIsolatedDefaults([
            TextPreferences.syntaxColoringKey: true,
            TextPreferences.diffSyntaxColoringKey: true,
            DiffViewMode.preferenceKey: DiffViewMode.unified.rawValue,
        ])
        defer { try? FileManager.default.removeItem(at: defaultsDirectory) }

        let diff = try Self.makeSampleDiff(oldLine: "let a = 1", newLine: "let a = 2")
        let result = CommitDiff(byteCount: 64, diff: diff, onlyWhitespaceChanges: false)
        let settings = AppSettingsStore(settings: EngineSettingsStore(persistence: InMemoryPersistence()))
        let cache = ReadOnlyDiffCache()
        let helper = DiffHeaderTests()

        let failingCounter = InvocationCounter()
        let failingSource = CommitFileDiffSource(
            commit: "commit-fail",
            file: CommitFileChange(path: "Fail.swift", originalPath: nil, status: "M", additions: 1, deletions: 1),
            fullDiffLoader: { _, _ in
                failingCounter.increment()
                return nil
            },
            imageLoader: { _ in .init(old: nil, new: nil) }
        )

        let failHost = NSHostingView(
            rootView: ReadOnlyFileDiffView(result: result, source: failingSource) { }
                .defaultAppStorage(defaults)
                .environment(\.appSettings, settings)
                .environment(\.readOnlyDiffCache, cache)
        )
        failHost.frame = NSRect(x: 0, y: 0, width: 700, height: 400)
        failHost.layoutSubtreeIfNeeded()

        await until {
            failHost.layoutSubtreeIfNeeded()
            return failingCounter.calls == 1
                && helper.descendants(DiffHunkTextContainer.self, in: failHost).first?.content != nil
        }
        #expect(cache.renderingCount == 0)

        // 失败兜底视图切换视图模式增量补齐时，绝不能把失败态泄漏进会话缓存。
        defaults.set(DiffViewMode.sideBySide.rawValue, forKey: DiffViewMode.preferenceKey)
        await helper.settle(failHost)
        #expect(cache.renderingCount == 0)

        // 纯文本文件正常完成后的 `DiffRendering(syntax: nil, ...)` 允许入缓存。
        defaults.set(DiffViewMode.unified.rawValue, forKey: DiffViewMode.preferenceKey)

        let plainPatch = Data("""
            diff --git a/notes.txt b/notes.txt
            --- a/notes.txt
            +++ b/notes.txt
            @@ -1 +1 @@
            -a
            +b

            """.utf8)
        let plainDiff = try RepositoryDiff(patch: plainPatch)
        let plainResult = CommitDiff(byteCount: plainPatch.count, diff: plainDiff, onlyWhitespaceChanges: false)
        let plainSource = CommitFileDiffSource(
            commit: "commit-plain",
            file: CommitFileChange(path: "notes.txt", originalPath: nil, status: "M", additions: 1, deletions: 1),
            fullDiffLoader: { _, _ in plainResult },
            imageLoader: { _ in .init(old: nil, new: nil) }
        )

        let plainHost = NSHostingView(
            rootView: ReadOnlyFileDiffView(result: plainResult, source: plainSource) { }
                .defaultAppStorage(defaults)
                .environment(\.appSettings, settings)
                .environment(\.readOnlyDiffCache, cache)
        )
        plainHost.frame = NSRect(x: 0, y: 0, width: 700, height: 400)
        plainHost.layoutSubtreeIfNeeded()

        await until {
            plainHost.layoutSubtreeIfNeeded()
            return cache.renderingCount == 1
        }

        let plainKey = Self.makeRenderingKey(
            commit: plainSource.commit,
            path: plainSource.file.path,
            patchDigest: plainResult.contentDigest,
            syntaxEnabled: true,
            warningKilobytes: settings.diffWarningKilobytes
        )
        let cachedPlain = try #require(cache.rendering(for: plainKey))
        #expect(cachedPlain.syntax == nil)
        #expect(cachedPlain.hasDetails(for: .unified))
    }

    /// 进行中被取消的只读 Diff 语法任务绝不写入会话缓存。
    @Test("取消的只读 Diff 渲染任务不写入缓存")
    func cancelledRenderingNotCached() async throws {
        let (defaults, defaultsDirectory) = try Self.makeIsolatedDefaults([
            TextPreferences.syntaxColoringKey: true,
            TextPreferences.diffSyntaxColoringKey: true,
            DiffViewMode.preferenceKey: DiffViewMode.unified.rawValue,
        ])
        defer { try? FileManager.default.removeItem(at: defaultsDirectory) }

        let diff = try Self.makeSampleDiff(oldLine: "let a = 1", newLine: "let a = 2")
        let result = CommitDiff(byteCount: 64, diff: diff, onlyWhitespaceChanges: false)
        let settings = AppSettingsStore(settings: EngineSettingsStore(persistence: InMemoryPersistence()))
        let cache = ReadOnlyDiffCache()
        let helper = DiffHeaderTests()

        let (startedStream, started) = AsyncStream<Void>.makeStream()
        let (releaseStream, release) = AsyncStream<Void>.makeStream()
        defer { release.finish() }

        let source = CommitFileDiffSource(
            commit: "commit-cancel",
            file: CommitFileChange(path: "Cancel.swift", originalPath: nil, status: "M", additions: 1, deletions: 1),
            fullDiffLoader: { _, _ in
                started.yield(())

                for await _ in releaseStream {
                    break
                }

                return result
            },
            imageLoader: { _ in .init(old: nil, new: nil) }
        )

        let host = NSHostingView(
            rootView: AnyView(
                ReadOnlyFileDiffView(result: result, source: source) { }
                    .defaultAppStorage(defaults)
                    .environment(\.appSettings, settings)
                    .environment(\.readOnlyDiffCache, cache)
            )
        )
        host.frame = NSRect(x: 0, y: 0, width: 700, height: 400)
        host.layoutSubtreeIfNeeded()

        var startedIterator = startedStream.makeAsyncIterator()
        _ = await startedIterator.next()

        // 销毁视图触发 `.task` 取消，再放行底层流确认不写入缓存。
        host.rootView = AnyView(Color.clear)
        await helper.settle(host)
        release.yield(())
        await helper.settle(host)

        #expect(cache.renderingCount == 0)
    }

    /// 图片缓存首帧直出且跳过二次加载；`.missingLFSObject`、失败与工作区 `.bottom` 图片均不入缓存。
    @Test("图片缓存命中直出且缺失 LFS、失败与工作区图片不入缓存")
    func imageDiffCacheHitAndExclusions() async throws {
        let png = try Self.makePNGData(width: 4, height: 4)
        let pointer = try #require(LFSPointer(oid: String(repeating: "a", count: 64), size: 128))
        let cache = ReadOnlyDiffCache()
        let helper = DiffHeaderTests()

        // 1. 两侧均为已解码图片：首次解码入缓存，销毁重建后直接命中缓存。
        let normalCounter = InvocationCounter()
        let normalID = "base\u{0}commit\u{0}shot.png\u{0}old\u{0}new"
        let host = NSHostingView(
            rootView: AnyView(
                ImageDiffView(placement: .top, id: normalID) {
                    normalCounter.increment()
                    return DiffImageContents(old: .data(png), new: .data(png))
                }
                .environment(\.readOnlyDiffCache, cache)
            )
        )
        host.frame = NSRect(x: 0, y: 0, width: 600, height: 400)
        host.layoutSubtreeIfNeeded()

        await until {
            host.layoutSubtreeIfNeeded()
            return cache.image(for: ReadOnlyDiffCache.ImageKey(id: normalID)) != nil
        }
        #expect(normalCounter.calls == 1)

        host.rootView = AnyView(Color.clear)
        await helper.settle(host)

        host.rootView = AnyView(
            ImageDiffView(placement: .top, id: normalID) {
                normalCounter.increment()
                return DiffImageContents(old: .data(png), new: .data(png))
            }
            .environment(\.readOnlyDiffCache, cache)
        )
        await helper.settle(host)
        #expect(normalCounter.calls == 1)

        // 2. 单侧含 `.missingLFSObject`、抛错失败与工作区 `.bottom` 均不得入只读缓存。
        try await expectNotCached(
            in: host,
            cache: cache,
            placement: .top,
            id: "base\u{0}commit\u{0}lfs.png\u{0}old\u{0}new"
        ) {
            DiffImageContents(old: .data(png), new: .missingLFSObject(pointer))
        }

        try await expectNotCached(
            in: host,
            cache: cache,
            placement: .top,
            id: "base\u{0}commit\u{0}broken.png\u{0}old\u{0}new"
        ) {
            throw CocoaError(.fileReadCorruptFile)
        }

        try await expectNotCached(
            in: host,
            cache: cache,
            placement: .bottom,
            id: "working-copy-image-id"
        ) {
            DiffImageContents(old: nil, new: .data(png))
        }
    }

    /// 常规单文件走 Blob 快路径且折叠段展开复用 `ImmutableReadCache`（零二次 Git）并保留 CRLF `\r`。
    @Test("Blob 快路径命中不可变缓存且 DiffEntireFile 保留 CRLF 换行")
    func blobFastPathImmutableCacheAndCRLFPreservation() async throws {
        // 1. `DiffEntireFile.splitBlobLines` 保留 CRLF 中的 `\r` 且不追加尾空行。
        let split = DiffEntireFile.splitBlobLines(Data("first\r\n\r\nthird\r\n".utf8))
        #expect(split[1] == Data("first\r".utf8))
        #expect(split[2] == Data("\r".utf8))
        #expect(split[3] == Data("third\r".utf8))
        #expect(split[4] == nil)
        #expect(DiffEntireFile.splitBlobLines(Data()).isEmpty)

        // 2. 真实仓库中验证 CRLF 文件经 `CommitFileDiffSource(runner:...)` 走 Blob 快路径并复用不可变缓存。
        let repoDirectory = try FileViewsTests.temporaryDirectory()
        let toolsDirectory = try FileViewsTests.temporaryDirectory()
        defer {
            try? FileManager.default.removeItem(at: repoDirectory)
            try? FileManager.default.removeItem(at: toolsDirectory)
        }

        let location = RepositoryLocation.local(path: repoDirectory.path)
        _ = try await FileViewsTests.initializeRepository(at: location)

        let logURL = toolsDirectory.appending(path: "blob-fast-path.log")
        let runner = try Self.makeLoggingRunner(location: location, tools: toolsDirectory, logURL: logURL)

        let fileURL = repoDirectory.appending(path: "CRLF.swift")
        let initialLines = (1 ... 20).map { "let line\($0) = \($0)\r\n" }.joined()
        try Data(initialLines.utf8).write(to: fileURL)
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-qm", "Add CRLF file"])

        var modifiedLines = (1 ... 20).map { "let line\($0) = \($0)\r\n" }
        modifiedLines[0] = "let line1 = 101\r\n"
        modifiedLines[19] = "let line20 = 202\r\n"
        try Data(modifiedLines.joined().utf8).write(to: fileURL)
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-qm", "Edit first and last CRLF lines"])

        let latestCommit = try await HistoryListTests.commit(at: 0, with: runner)
        let change = CommitFileChange(path: "CRLF.swift", originalPath: nil, status: "M", additions: 2, deletions: 2)
        let commitDiff = try await RepositoryHistory(runner: runner).diff(in: latestCommit.id, file: change)
        let parsedDiff = try #require(commitDiff.diff)

        try Data().write(to: logURL)

        let source = CommitFileDiffSource(runner: runner, commit: latestCommit.id, file: change)
        let entireFile = source.entireFile(for: parsedDiff)
        let outcome = await source.loadSyntax(
            for: parsedDiff,
            diffOptions: DiffOptions(),
            syntaxEnabled: true,
            warningKilobytes: 1000,
            entireFile: entireFile
        )

        guard case .completed(let syntax) = outcome else {
            Issue.record("预期常规单文件 Blob 快路径着色成功")
            return
        }

        #expect(syntax != nil)
        #expect(Self.syntaxLoadCount(in: logURL) == 1)
        #expect(Self.fullDiffShowCount(in: logURL) == 0)

        // 展开中间未改动折叠段：命中 `ImmutableReadCache`，零二次 Git 且完整保留 `\r`。
        let unfolded = try #require(await entireFile.unchangedHunk(id: -1, old: 6, new: 6, count: 3))
        #expect(unfolded.lines.map(\.content) == [
            Data("let line6 = 6\r".utf8),
            Data("let line7 = 7\r".utf8),
            Data("let line8 = 8\r".utf8),
        ])
        #expect(Self.syntaxLoadCount(in: logURL) == 1)
    }

    /// 子模块、符号链接、组合 Diff 与类型变更均跳过 Blob 快路径并自动回退 `fullDiffLoader`。
    @Test("非常规只读 Diff 自动回退整文件补丁加载器")
    func nonRegularDiffsFallBackToFullDiffLoader() async throws {
        let oidOld = String(repeating: "1", count: 40)
        let oidNew = String(repeating: "2", count: 40)
        let zeroOID = String(repeating: "0", count: 40)

        let submodulePatch = Data("""
            diff --git a/sub b/sub
            index \(oidOld)..\(oidNew) 160000
            --- a/sub
            +++ b/sub
            @@ -1 +1 @@
            -Subproject commit \(oidOld)
            +Subproject commit \(oidNew)

            """.utf8)
        let symlinkPatch = Data("""
            diff --git a/link.swift b/link.swift
            index \(oidOld)..\(oidNew) 120000
            --- a/link.swift
            +++ b/link.swift
            @@ -1 +1 @@
            -old.swift
            +new.swift

            """.utf8)
        let combinedPatch = Data("""
            diff --cc merge.swift
            index \(oidOld),\(oidOld)..\(oidNew)
            --- a/merge.swift
            +++ b/merge.swift
            @@@ -1,1 -1,1 +1,1 @@@
            --let a = 1
            ++let a = 2

            """.utf8)
        let typeChangePatch = Data("""
            diff --git a/item.swift b/item.swift
            deleted file mode 100644
            index \(oidOld)..\(zeroOID)
            --- a/item.swift
            +++ /dev/null
            @@ -1 +0,0 @@
            -let old = 1
            diff --git a/item.swift b/item.swift
            new file mode 120000
            index \(zeroOID)..\(oidNew)
            --- /dev/null
            +++ b/item.swift
            @@ -0,0 +1 @@
            +target.swift

            """.utf8)

        #expect(CommitFileDiffSource.regularBlobObjectIDs(in: try RepositoryDiff(patch: submodulePatch)) == nil)
        #expect(CommitFileDiffSource.regularBlobObjectIDs(in: try RepositoryDiff(patch: symlinkPatch)) == nil)
        #expect(CommitFileDiffSource.regularBlobObjectIDs(in: try RepositoryDiff(patch: combinedPatch)) == nil)
        #expect(CommitFileDiffSource.regularBlobObjectIDs(in: try RepositoryDiff(patch: typeChangePatch)) == nil)

        let blobCounter = InvocationCounter()
        let fallbackCounter = InvocationCounter()
        let symlinkDiff = try RepositoryDiff(patch: symlinkPatch)
        let symlinkResult = CommitDiff(byteCount: symlinkPatch.count, diff: symlinkDiff, onlyWhitespaceChanges: false)

        let fallbackSource = CommitFileDiffSource(
            commit: "commit-fallback",
            file: CommitFileChange(path: "link.swift", originalPath: nil, status: "M", additions: 1, deletions: 1),
            fullDiffLoader: { _, _ in
                fallbackCounter.increment()
                return symlinkResult
            },
            blobSyntaxLoader: { _, _, _, _, _ in
                blobCounter.increment()
                return nil
            },
            imageLoader: { _ in .init(old: nil, new: nil) }
        )

        _ = await fallbackSource.loadSyntax(
            for: symlinkDiff,
            diffOptions: DiffOptions(),
            syntaxEnabled: true,
            warningKilobytes: 1000
        )

        #expect(blobCounter.calls == 0)
        #expect(fallbackCounter.calls == 1)
    }
}
