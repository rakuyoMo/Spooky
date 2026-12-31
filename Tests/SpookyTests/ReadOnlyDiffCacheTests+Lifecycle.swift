import AppKit
import Foundation
import SpookyDomain
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Deferred Budget Accounting & On-Screen Eviction Resilience

extension ReadOnlyDiffCacheTests {
    /// 持有可触发重绘环境状态的宿主视图，用于在不改变图片 `id` 时触发 `ImageDiffView` 重求值。
    private struct RedrawableImageHost: View {
        /// 仅用于切换环境外观、不改变 `ImageDiffView.id` 的外观标记。
        let colorScheme: ColorScheme

        /// 图片对照稳定标识。
        let id: String

        /// 共享只读缓存。
        let cache: ReadOnlyDiffCache

        /// 底层图片加载闭包。
        let load: () async throws -> DiffImageContents

        /// 挂载变更集 `.top` 模式图片对照视图并注入共享缓存与外观。
        var body: some View {
            ImageDiffView(placement: .top, id: id, load: load)
                .environment(\.readOnlyDiffCache, cache)
                .environment(\.colorScheme, colorScheme)
        }
    }

    /// 延迟加载 `DiffEntireFile` 展开整文件时，缓存必须即时重算字节预算并淘汰超单条上限或超总预算条目；
    /// `store(_:)` 回退路径估算与实际落定字节不一致时同样重算。
    @Test("延迟加载的 DiffEntireFile 全文计入只读缓存单条与总字节淘汰预算")
    func deferredEntireFileLoadTriggersBudgetRecalculationAndEviction() async throws {
        let diff = try Self.makeSampleDiff(oldLine: "let a = 1", newLine: "let a = 2")
        let keyA = Self.makeRenderingKey(commit: "blob-a", path: "a.swift")
        let keyB = Self.makeRenderingKey(commit: "blob-b", path: "b.swift")

        // 1. 单条超限：入缓存时 `cachedByteCount == 0`，展开加载超 2048 B 全文后必须被即时淘汰。
        let cache = ReadOnlyDiffCache(
            maxRenderingEntries: 16,
            maxRenderingBytes: 4096,
            maxSingleRenderingBytes: 2048
        )
        let largeLine = Data(repeating: 0x61, count: 600)
        let entireA = DiffEntireFile(readLines: {
            [1: largeLine, 2: largeLine, 3: largeLine, 4: largeLine]
        })
        let entireB = DiffEntireFile(readLines: {
            [1: largeLine, 2: largeLine, 3: largeLine, 4: largeLine]
        })

        let renderingA = await DiffRendering(diff: diff, viewMode: .sideBySide, entireFile: entireA) { nil }
        let renderingB = await DiffRendering(diff: diff, viewMode: .sideBySide, entireFile: entireB) { nil }
        cache.storeRendering(renderingA, for: keyA)
        cache.storeRendering(renderingB, for: keyB)
        #expect(cache.rendering(for: keyA) != nil)
        #expect(cache.rendering(for: keyB) != nil)

        let hunkA = await entireA.unchangedHunk(id: -1, old: 1, new: 1, count: 2)
        #expect(hunkA != nil)
        #expect(cache.rendering(for: keyA) == nil)
        #expect(cache.renderingBytes <= 4096)

        // 2. 总字节超限但单条未超限：按 LRU 淘汰最久未使用条目并保持总字节不超上限。
        let mediumLine = Data(repeating: 0x62, count: 700)
        let lruCache = ReadOnlyDiffCache(
            maxRenderingEntries: 16,
            maxRenderingBytes: 3000,
            maxSingleRenderingBytes: 2500
        )
        let entireOld = DiffEntireFile(readLines: { [1: mediumLine, 2: mediumLine] })
        let entireNew = DiffEntireFile(readLines: { [1: mediumLine, 2: mediumLine] })
        let renderingOld = await DiffRendering(diff: diff, viewMode: .sideBySide, entireFile: entireOld) { nil }
        let renderingNew = await DiffRendering(diff: diff, viewMode: .sideBySide, entireFile: entireNew) { nil }

        lruCache.storeRendering(renderingOld, for: keyA)
        lruCache.storeRendering(renderingNew, for: keyB)

        _ = await entireOld.unchangedHunk(id: -1, old: 1, new: 1, count: 1)
        _ = await entireNew.unchangedHunk(id: -1, old: 1, new: 1, count: 1)

        #expect(lruCache.renderingBytes <= 3000)
        #expect(lruCache.renderingCount == 1)
        #expect(lruCache.rendering(for: keyA) == nil)
        #expect(lruCache.rendering(for: keyB) != nil)

        // 3. `store(_:)` 初始估算与实际 `newLines` 落定字节不一致（如重复新行号）时同步重计费。
        let storeCache = ReadOnlyDiffCache(
            maxRenderingEntries: 16,
            maxRenderingBytes: 16_384,
            maxSingleRenderingBytes: 16_384
        )
        let duplicatePayload = String(repeating: "x", count: 500)
        let duplicatePatch = Data("""
            diff --git a/dup.swift b/dup.swift
            --- a/dup.swift
            +++ b/dup.swift
            @@ -0,0 +1,1 @@
            +\(duplicatePayload)
            @@ -0,0 +1,1 @@
            +\(duplicatePayload)

            """.utf8)
        let duplicateDiff = try RepositoryDiff(patch: duplicatePatch)
        let storeEntire = DiffEntireFile(read: { nil })
        let storeRendering = await DiffRendering(diff: diff, viewMode: .sideBySide, entireFile: storeEntire) { nil }
        let storeKey = Self.makeRenderingKey(commit: "store-mismatch", path: "dup.swift")

        storeCache.storeRendering(storeRendering, for: storeKey)
        storeEntire.store(duplicateDiff)
        _ = await storeEntire.unchangedHunk(id: -1, old: 1, new: 1, count: 1)

        #expect(storeCache.renderingBytes == storeRendering.estimatedBytes)
    }

    /// `DiffEntireFile` 首次落定后多次展开折叠区复用单次读取并仅通知一次观察者，
    /// 同时覆盖 `store(_:)`、并发双调落定一致性与失败重试归零重算。
    @Test("DiffEntireFile 命中缓存零重复读取与通知且并发与重试一致")
    func entireFileCachesByteCountAcrossRepeatedUnfoldsConcurrencyAndRetry() async throws {
        let lines: [Int: Data] = Dictionary(
            uniqueKeysWithValues: (1 ... 12).map { ($0, Data("line-\($0)-payload".utf8)) }
        )

        // 1. `newText()` 首次加载后连续多次展开多段折叠区，仅读取并通知一次。
        var readCalls = 0
        var observerCalls = 0
        let lazyFile = DiffEntireFile(readLines: {
            readCalls += 1
            return lines
        })
        _ = lazyFile.addByteCountObserver { observerCalls += 1 }

        for segment in 0 ..< 4 {
            let start = segment * 3 + 1
            let hunk = await lazyFile.unchangedHunk(id: -(segment + 1), old: start, new: start, count: 2)
            #expect(hunk?.lines.count == 2)
        }

        #expect(readCalls == 1)
        #expect(lazyFile.cachedByteCount > 0)
        #expect(observerCalls == 1)

        // 2. `store(_:)` 注入整文件后连续展开多段折叠区，不触发回退读取且仅通知一次观察者。
        let patch = Data("""
            diff --git a/sample.swift b/sample.swift
            --- a/sample.swift
            +++ b/sample.swift
            @@ -1,4 +1,4 @@
             line 1
             line 2
             line 3
             line 4

            """.utf8)
        var storedReadCalls = 0
        var storedObserverCalls = 0
        let storedFile = DiffEntireFile(read: {
            storedReadCalls += 1
            return nil
        })
        _ = storedFile.addByteCountObserver { storedObserverCalls += 1 }
        storedFile.store(try RepositoryDiff(patch: patch))

        for lineNumber in 1 ... 4 {
            let hunk = await storedFile.unchangedHunk(id: -lineNumber, old: lineNumber, new: lineNumber, count: 1)
            #expect(hunk?.lines.count == 1)
        }

        #expect(storedReadCalls == 0)
        #expect(storedFile.cachedByteCount > 0)
        #expect(storedObserverCalls == 1)

        await verifyConcurrentAndRetryByteCount(lines: lines)
    }

    /// 核验并发双调 `DiffEntireFile` 共享单次落定计费，以及首次失败归零后重试成功重算。
    private func verifyConcurrentAndRetryByteCount(lines: [Int: Data]) async {
        // 1. 并发双调等待同一读取任务：放行后任一调用方返回时字节数均已落定且仅通知一次。
        let (startedStream, started) = AsyncStream<Void>.makeStream()
        let (releaseStream, release) = AsyncStream<Void>.makeStream()
        defer { release.finish() }

        var concurrentReads = 0
        var concurrentObservers = 0
        let concurrentFile = DiffEntireFile(readLines: {
            concurrentReads += 1
            started.yield(())

            for await _ in releaseStream {
                break
            }

            return lines
        })
        _ = concurrentFile.addByteCountObserver { concurrentObservers += 1 }

        let firstTask = Task { await concurrentFile.unchangedHunk(id: -1, old: 1, new: 1, count: 2) }
        let secondTask = Task { await concurrentFile.unchangedHunk(id: -2, old: 4, new: 4, count: 2) }

        var startedIterator = startedStream.makeAsyncIterator()
        _ = await startedIterator.next()
        release.yield(())

        let (firstHunk, secondHunk) = await (firstTask.value, secondTask.value)
        #expect(firstHunk?.lines.count == 2)
        #expect(secondHunk?.lines.count == 2)
        #expect(concurrentReads == 1)
        #expect(concurrentFile.cachedByteCount > 0)
        #expect(concurrentObservers == 1)

        // 2. 首次读取失败归零并清理任务，后续重试成功时重算一次，再次命中不重复读取或通知。
        var attempt = 0
        var retryObservers = 0
        let retryFile = DiffEntireFile(readLines: {
            attempt += 1
            return attempt == 1 ? nil : lines
        })
        _ = retryFile.addByteCountObserver { retryObservers += 1 }

        #expect(await retryFile.unchangedHunk(id: -1, old: 1, new: 1, count: 2) == nil)
        #expect(retryFile.cachedByteCount == 0)
        #expect(attempt == 1)
        #expect(retryObservers == 0)

        #expect(await retryFile.unchangedHunk(id: -1, old: 1, new: 1, count: 2)?.lines.count == 2)
        #expect(retryFile.cachedByteCount > 0)
        #expect(attempt == 2)
        #expect(retryObservers == 1)

        #expect(await retryFile.unchangedHunk(id: -2, old: 3, new: 3, count: 2)?.lines.count == 2)
        #expect(attempt == 2)
        #expect(retryObservers == 1)
    }

    /// 并发调用共享同一在途失败且不穿透发起重复读取，后续调用正常重试；
    /// `store(_:)` 覆盖在途慢任务后，滞后完成的旧任务不得污染新代际的 `cachedByteCount` 或清空 `loading`。
    @Test("DiffEntireFile 共享在途失败防穿透且代际守卫隔离滞后旧任务")
    func entireFileSharesInFlightFailureAndGuardsStaleCompletionByGeneration() async throws {
        let lines: [Int: Data] = [
            1: Data("retry line 1".utf8),
            2: Data("retry line 2".utf8),
            3: Data("retry line 3".utf8),
            4: Data("retry line 4".utf8),
        ]

        // 1. 两个并发调用挂起在同一失败读取上：共享同一次 nil 结果且只发起 1 次读取，结束后再次调用可重试成功。
        let (failStartedStream, failStarted) = AsyncStream<Void>.makeStream()
        let (failReleaseStream, failRelease) = AsyncStream<Void>.makeStream()
        defer {
            failStarted.finish()
            failRelease.finish()
        }

        var readCalls = 0
        let sharedFailFile = DiffEntireFile(readLines: {
            readCalls += 1

            if readCalls == 1 {
                failStarted.yield(())

                for await _ in failReleaseStream {
                    break
                }

                return nil
            }

            return lines
        })

        let callerA = Task { await sharedFailFile.unchangedHunk(id: -1, old: 1, new: 1, count: 2) }
        let callerB = Task { await sharedFailFile.unchangedHunk(id: -2, old: 3, new: 3, count: 2) }

        var failStartedIterator = failStartedStream.makeAsyncIterator()
        _ = await failStartedIterator.next()
        await Task.yield()

        failRelease.yield(())
        let (hunkA, hunkB) = await (callerA.value, callerB.value)

        #expect(hunkA == nil)
        #expect(hunkB == nil)
        #expect(readCalls == 1)
        #expect(sharedFailFile.cachedByteCount == 0)

        let retried = await sharedFailFile.unchangedHunk(id: -3, old: 1, new: 1, count: 2)
        #expect(retried?.lines.count == 2)
        #expect(readCalls == 2)
        #expect(sharedFailFile.cachedByteCount > 0)

        try await verifyStoreSupersedesSlowInFlightRead()
        try await verifyBinaryStoreSupersedesStaleSuccess(lines: lines)
    }

    /// 核验 `store(_:)` 覆盖在途慢任务后，旧任务滞后返回 `nil` 时不得清零新代际字节数或清空 `loading`。
    private func verifyStoreSupersedesSlowInFlightRead() async throws {
        let (slowStartedStream, slowStarted) = AsyncStream<Void>.makeStream()
        let (slowReleaseStream, slowRelease) = AsyncStream<Void>.makeStream()
        defer {
            slowStarted.finish()
            slowRelease.finish()
        }

        var slowReadCalls = 0
        let supersededFile = DiffEntireFile(readLines: {
            slowReadCalls += 1

            if slowReadCalls == 1 {
                slowStarted.yield(())

                for await _ in slowReleaseStream {
                    break
                }
            }

            return nil
        })

        let slowCaller = Task { await supersededFile.unchangedHunk(id: -1, old: 1, new: 1, count: 1) }

        var slowStartedIterator = slowStartedStream.makeAsyncIterator()
        _ = await slowStartedIterator.next()

        let storedPatch = Data("""
            diff --git a/stored.swift b/stored.swift
            --- a/stored.swift
            +++ b/stored.swift
            @@ -1,2 +1,2 @@
             stored line 1
             stored line 2

            """.utf8)
        supersededFile.store(try RepositoryDiff(patch: storedPatch))

        slowRelease.yield(())
        let slowResult = await slowCaller.value

        #expect(slowResult == nil)
        #expect(slowReadCalls == 1)
        #expect(supersededFile.cachedByteCount > 0)

        let storedHunk = await supersededFile.unchangedHunk(id: -2, old: 1, new: 1, count: 2)
        #expect(storedHunk?.lines.map(\.content) == [Data("stored line 1".utf8), Data("stored line 2".utf8)])
        #expect(slowReadCalls == 1)
        #expect(supersededFile.cachedByteCount > 0)
    }

    /// 核验 `store(_:)` 注入二进制补丁覆盖旧在途成功任务时递增代际、清空 `loading` 并归零字节数。
    private func verifyBinaryStoreSupersedesStaleSuccess(lines: [Int: Data]) async throws {
        let (binStartedStream, binStarted) = AsyncStream<Void>.makeStream()
        let (binReleaseStream, binRelease) = AsyncStream<Void>.makeStream()
        defer {
            binStarted.finish()
            binRelease.finish()
        }

        var binReadCalls = 0
        let binarySupersededFile = DiffEntireFile(readLines: {
            binReadCalls += 1

            if binReadCalls == 1 {
                binStarted.yield(())

                for await _ in binReleaseStream {
                    break
                }
            }

            return lines
        })

        let staleSuccessCaller = Task { await binarySupersededFile.unchangedHunk(id: -1, old: 1, new: 1, count: 1) }

        var binStartedIterator = binStartedStream.makeAsyncIterator()
        _ = await binStartedIterator.next()

        let binaryPatch = Data("""
            diff --git a/asset.bin b/asset.bin
            Binary files /dev/null and b/asset.bin differ

            """.utf8)
        binarySupersededFile.store(try RepositoryDiff(patch: binaryPatch))

        binRelease.yield(())
        _ = await staleSuccessCaller.value

        #expect(binarySupersededFile.cachedByteCount == 0)
        #expect(binReadCalls == 1)

        // `loading` 已被二进制覆盖清空，后续调用正常重新发起读取。
        let afterBinaryRetry = await binarySupersededFile.unchangedHunk(id: -2, old: 1, new: 1, count: 2)
        #expect(afterBinaryRetry?.lines.count == 2)
        #expect(binReadCalls == 2)
        #expect(binarySupersededFile.cachedByteCount > 0)
    }

    /// 文本缓存命中首帧直出后，在屏期间若被共享 LRU 驱逐，后续不改变 `TaskKey` 的重绘不得退回永久加载占位。
    @Test("文本缓存命中后在屏期间遭 LRU 淘汰重绘仍保留正文")
    func onScreenReadOnlyDiffSurvivesCacheEvictionOnRedraw() async throws {
        let (defaults, defaultsDirectory) = try Self.makeIsolatedDefaults([
            TextPreferences.syntaxColoringKey: true,
            TextPreferences.diffSyntaxColoringKey: true,
            TextPreferences.tabWidthKey: 4,
            DiffViewMode.preferenceKey: DiffViewMode.unified.rawValue,
        ])
        defer { try? FileManager.default.removeItem(at: defaultsDirectory) }

        let diff = try Self.makeSampleDiff(oldLine: "let a = 1", newLine: "let\tb = 2")
        let result = CommitDiff(byteCount: 64, diff: diff, onlyWhitespaceChanges: false)
        let settings = AppSettingsStore(settings: EngineSettingsStore(persistence: InMemoryPersistence()))
        let key = Self.makeRenderingKey(
            commit: "commit-evict",
            path: "Evict.swift",
            patchDigest: result.contentDigest,
            syntaxEnabled: true,
            warningKilobytes: settings.diffWarningKilobytes
        )
        let otherKey = Self.makeRenderingKey(commit: "commit-other", path: "Other.swift")

        let prewarmed = await DiffRendering(
            diff: diff,
            viewMode: .unified,
            entireFile: DiffEntireFile(read: { nil })
        ) {
            DiffSyntax(
                old: [[SyntaxSpan(length: 3, style: .keyword)]],
                new: [[SyntaxSpan(length: 3, style: .keyword)]]
            )
        }

        // 单槽缓存先预热目标键，确保挂载首帧直接命中共享缓存。
        let cache = ReadOnlyDiffCache(maxRenderingEntries: 1)
        cache.storeRendering(prewarmed, for: key)

        let counter = InvocationCounter()
        let source = CommitFileDiffSource(
            commit: "commit-evict",
            file: CommitFileChange(path: "Evict.swift", originalPath: nil, status: "M", additions: 1, deletions: 1),
            fullDiffLoader: { _, _ in
                counter.increment()
                return result
            },
            imageLoader: { _ in .init(old: nil, new: nil) }
        )

        let helper = DiffHeaderTests()
        let host = NSHostingView(
            rootView: ReadOnlyFileDiffView(result: result, source: source) { }
                .defaultAppStorage(defaults)
                .environment(\.appSettings, settings)
                .environment(\.readOnlyDiffCache, cache)
        )
        host.frame = NSRect(x: 0, y: 0, width: 700, height: 400)
        host.layoutSubtreeIfNeeded()
        await helper.settle(host)

        #expect(helper.descendants(DiffHunkTextContainer.self, in: host).first?.content != nil)
        #expect(counter.calls == 0)

        // 在屏期间驱逐目标键，再仅修改 `tabWidth` 触发重绘（不改变 `TaskKey`）。
        cache.storeRendering(prewarmed, for: otherKey)
        #expect(cache.rendering(for: key) == nil)

        defaults.set(8, forKey: TextPreferences.tabWidthKey)
        await helper.settle(host)

        let container = helper.descendants(DiffHunkTextContainer.self, in: host).first
        #expect(container?.content != nil)
        #expect(container?.style?.tabWidth == 8)
        #expect(helper.descendants(NSProgressIndicator.self, in: host).isEmpty)
        #expect(counter.calls == 0)
    }

    /// 图片缓存命中首帧直出后，在屏期间若被共享图片桶驱逐，后续刷新外观或切换模式不得退回永久加载占位。
    @Test("图片缓存命中后在屏期间遭 LRU 淘汰重绘仍保留已解码图片")
    func onScreenImageDiffSurvivesCacheEvictionOnRedraw() async throws {
        let png = try Self.makePNGData(width: 8, height: 8)
        let decoded = try DecodedImage(png)
        let pair = ImageDiffPair(old: decoded, new: decoded)
        let imageID = "base\u{0}commit\u{0}evict.png\u{0}old\u{0}new"

        let cache = ReadOnlyDiffCache(maxImageEntries: 1)
        cache.storeImage(pair, for: ReadOnlyDiffCache.ImageKey(id: imageID))

        let counter = InvocationCounter()
        let loader: () async throws -> DiffImageContents = {
            counter.increment()
            return DiffImageContents(old: .data(png), new: .data(png))
        }

        let helper = DiffHeaderTests()
        let host = NSHostingView(
            rootView: RedrawableImageHost(
                colorScheme: .light,
                id: imageID,
                cache: cache,
                load: loader
            )
        )
        host.frame = NSRect(x: 0, y: 0, width: 600, height: 400)
        host.layoutSubtreeIfNeeded()
        await helper.settle(host)

        #expect(helper.descendants(NSProgressIndicator.self, in: host).isEmpty)
        #expect(!helper.descendants(NSSegmentedControl.self, in: host).isEmpty)
        #expect(counter.calls == 0)

        // 驱逐当前在屏图片键，再改变外观触发重绘（`id` 不变，`.task(id:)` 不重跑）。
        cache.storeImage(pair, for: ReadOnlyDiffCache.ImageKey(id: "other-image-id"))
        #expect(cache.image(for: ReadOnlyDiffCache.ImageKey(id: imageID)) == nil)

        host.rootView = RedrawableImageHost(
            colorScheme: .dark,
            id: imageID,
            cache: cache,
            load: loader
        )
        await helper.settle(host)

        #expect(helper.descendants(NSProgressIndicator.self, in: host).isEmpty)
        #expect(!helper.descendants(NSSegmentedControl.self, in: host).isEmpty)
        #expect(counter.calls == 0)
    }

    /// 缩写对象哈希必须被 `CommitFileDiffSource.regularBlobObjectIDs` 拒绝并平滑回退 `fullDiffLoader`，
    /// 而完整 40 位 SHA-1 与 64 位 SHA-256 哈希正常通过。
    @Test("缩写对象哈希跳过 Blob 快路径并回退整文件补丁加载器")
    func abbreviatedObjectIDsSkipBlobFastPathAndFallBackToFullDiff() async throws {
        let shortPatch = Data("""
            diff --git a/Short.swift b/Short.swift
            index 1234567..89abcde 100644
            --- a/Short.swift
            +++ b/Short.swift
            @@ -1 +1 @@
            -let a = 1
            +let a = 2

            """.utf8)
        let shortDiff = try RepositoryDiff(patch: shortPatch)
        #expect(CommitFileDiffSource.regularBlobObjectIDs(in: shortDiff) == nil)

        let sha1Old = String(repeating: "a", count: 40)
        let sha1New = String(repeating: "b", count: 40)
        let sha1Patch = Data("""
            diff --git a/Full.swift b/Full.swift
            index \(sha1Old)..\(sha1New) 100644
            --- a/Full.swift
            +++ b/Full.swift
            @@ -1 +1 @@
            -let a = 1
            +let a = 2

            """.utf8)
        let sha1IDs = try #require(CommitFileDiffSource.regularBlobObjectIDs(in: try RepositoryDiff(patch: sha1Patch)))
        #expect(sha1IDs.old == sha1Old)
        #expect(sha1IDs.new == sha1New)

        let sha256Old = String(repeating: "c", count: 64)
        let sha256New = String(repeating: "d", count: 64)
        let sha256Patch = Data("""
            diff --git a/Full256.swift b/Full256.swift
            index \(sha256Old)..\(sha256New) 100644
            --- a/Full256.swift
            +++ b/Full256.swift
            @@ -1 +1 @@
            -let a = 1
            +let a = 2

            """.utf8)
        let sha256IDs = try #require(
            CommitFileDiffSource.regularBlobObjectIDs(in: try RepositoryDiff(patch: sha256Patch))
        )
        #expect(sha256IDs.old == sha256Old)
        #expect(sha256IDs.new == sha256New)

        let blobCounter = InvocationCounter()
        let fallbackCounter = InvocationCounter()
        let shortResult = CommitDiff(byteCount: shortPatch.count, diff: shortDiff, onlyWhitespaceChanges: false)
        let source = CommitFileDiffSource(
            commit: String(repeating: "1", count: 40),
            file: CommitFileChange(path: "Short.swift", originalPath: nil, status: "M", additions: 1, deletions: 1),
            fullDiffLoader: { _, _ in
                fallbackCounter.increment()
                return shortResult
            },
            blobSyntaxLoader: { _, _, _, _, _ in
                blobCounter.increment()
                return nil
            },
            imageLoader: { _ in .init(old: nil, new: nil) }
        )

        _ = await source.loadSyntax(
            for: shortDiff,
            diffOptions: DiffOptions(),
            syntaxEnabled: true,
            warningKilobytes: 1000
        )

        #expect(blobCounter.calls == 0)
        #expect(fallbackCounter.calls == 1)
    }

    /// `cat-file --batch` 瞬时失败或对象缺失时，`loadSyntax` 必须直接返回 `.failed` 且不发起二次 `readBlob` 探测；
    /// 超出 `warningKilobytes` 时正常返回 `.completed(nil)` 且仅执行单次 `cat-file --batch`。
    @Test("Blob 语法着色直接透传错误且消除事后二次 readBlob 探测")
    func blobSyntaxErrorPropagatesWithoutPostHocReadBlobProbe() async throws {
        let repoDirectory = try FileViewsTests.temporaryDirectory()
        let toolsDirectory = try FileViewsTests.temporaryDirectory()
        defer {
            try? FileManager.default.removeItem(at: repoDirectory)
            try? FileManager.default.removeItem(at: toolsDirectory)
        }

        let location = RepositoryLocation.local(path: repoDirectory.path)
        let baseRunner = try await FileViewsTests.initializeRepository(at: location)

        let fileURL = repoDirectory.appending(path: "Probe.swift")
        let body = (1 ... 40).map { "let item\($0) = \"\(String(repeating: "v", count: 40))\"\n" }.joined()
        try Data("let before = 1\n".utf8).write(to: fileURL)
        _ = try await baseRunner.run(["add", "--all"])
        _ = try await baseRunner.run(["commit", "-qm", "v1"])

        try Data(body.utf8).write(to: fileURL)
        _ = try await baseRunner.run(["add", "--all"])
        _ = try await baseRunner.run(["commit", "-qm", "v2"])

        let latestCommit = try await HistoryListTests.commit(at: 0, with: baseRunner)
        let change = CommitFileChange(path: "Probe.swift", originalPath: nil, status: "M", additions: 40, deletions: 1)
        let commitDiff = try await RepositoryHistory(runner: baseRunner).diff(in: latestCommit.id, file: change)
        let parsedDiff = try #require(commitDiff.diff)

        // 1. 瞬时失败场景：仅 `cat-file --batch` 失败、`cat-file blob` 可成功，验证不误判为 `.completed(nil)` 且零 `readBlob`。
        let transientLog = toolsDirectory.appending(path: "transient.log")
        let transientRunner = try Self.makeBatchFailingRunner(
            location: location,
            tools: toolsDirectory,
            logURL: transientLog
        )
        let transientSource = CommitFileDiffSource(runner: transientRunner, commit: latestCommit.id, file: change)
        let transientOutcome = await transientSource.loadSyntax(
            for: parsedDiff,
            diffOptions: DiffOptions(),
            syntaxEnabled: true,
            warningKilobytes: 1000
        )

        #expect(transientOutcome == .failed)
        #expect(Self.catFileBlobCount(in: transientLog) == 0)

        // 2. 对象缺失场景：声明不存在的 40 位 OID，必须返回 `.failed` 且零 `readBlob`。
        let missingLog = toolsDirectory.appending(path: "missing.log")
        let loggingRunner = try Self.makeLoggingRunner(
            location: location,
            tools: toolsDirectory,
            logURL: missingLog
        )
        let missingOID = String(repeating: "f", count: 40)
        let missingPatch = Data("""
            diff --git a/Probe.swift b/Probe.swift
            index \(missingOID)..\(missingOID) 100644
            --- a/Probe.swift
            +++ b/Probe.swift
            @@ -1 +1 @@
            -let a = 1
            +let a = 2

            """.utf8)
        let missingDiff = try RepositoryDiff(patch: missingPatch)
        let missingSource = CommitFileDiffSource(runner: loggingRunner, commit: latestCommit.id, file: change)
        let missingOutcome = await missingSource.loadSyntax(
            for: missingDiff,
            diffOptions: DiffOptions(),
            syntaxEnabled: true,
            warningKilobytes: 1000
        )

        #expect(missingOutcome == .failed)
        #expect(Self.catFileBlobCount(in: missingLog) == 0)

        // 3. 超 `warningKilobytes` 场景：正常完成返回 `.completed(nil)`，总 `cat-file` 调用仅为 1 次 `--batch`、零 `cat-file blob`。
        try Data().write(to: missingLog)
        let oversizedOutcome = await missingSource.loadSyntax(
            for: parsedDiff,
            diffOptions: DiffOptions(),
            syntaxEnabled: true,
            warningKilobytes: 1
        )

        #expect(oversizedOutcome == .completed(nil))
        #expect(Self.syntaxLoadCount(in: missingLog) == 1)
        #expect(Self.catFileBlobCount(in: missingLog) == 0)
    }
}

// MARK: - Private Lifecycle Helpers

extension ReadOnlyDiffCacheTests {
    /// 构造仅让 `cat-file --batch` 退出失败、放行其余命令（含 `cat-file blob`）的隔离执行器。
    private static func makeBatchFailingRunner(
        location: RepositoryLocation,
        tools: URL,
        logURL: URL
    ) throws -> GitRunner {
        let scriptURL = tools.appending(path: "batch-failing-git")
        let script = """
            #!/bin/sh
            set -eu
            printf '%s\\n' "$*" >> \(GitRunner.shellQuoted(logURL.path))
            case "$*" in
                *"cat-file --batch"*)
                    echo 'transient batch error' >&2
                    exit 17
                    ;;
            esac
            exec /usr/bin/git "$@"

            """

        try Data(script.utf8).write(to: scriptURL)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: scriptURL.path)

        return GitRunner(
            location: location,
            executablePath: scriptURL.path,
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": "/dev/null",
                "GIT_CONFIG_SYSTEM": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
            ])
        )
    }

    /// 统计日志中直接调用 `cat-file blob`（即 `readBlob`）的次数。
    private static func catFileBlobCount(in logURL: URL) -> Int {
        guard let text = try? String(contentsOf: logURL, encoding: .utf8) else {
            return 0
        }

        return text
            .split(whereSeparator: \.isNewline)
            .filter { $0.contains("cat-file blob") }
            .count
    }
}
