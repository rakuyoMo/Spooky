import AppKit
import Foundation
import SpookyDomain
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - ReadOnlyDiffCacheTests

/// 只读 Diff 渲染缓存、增量模式补齐与生命周期隔离测试。
@MainActor
@Suite(.serialized)
struct ReadOnlyDiffCacheTests {
    /// 模拟变更集行滚出视口被回收再滑回的布尔开关宿主视图。
    private struct RecyclingDetailHost: View {
        /// 当前是否挂载提交详情视图。
        let mounted: Bool

        /// 承载提交变更集与缓存的仓库会话。
        let session: RepositorySession

        /// 通过条件分支销毁与重建 `CommitDetailView`。
        var body: some View {
            if mounted {
                CommitDetailView(history: session.history, session: session)
            } else {
                Color.clear
            }
        }
    }

    /// 字体与系统颜色测量依赖已初始化的 AppKit 应用环境。
    init() {
        _ = NSApplication.shared
    }

    /// 已加载过的只读文件 Diff 销毁重建（模拟滚出视口回收后滑回）时，
    /// 重建首帧即直接渲染正文，不回退到加载占位，也不重复执行底层语法 / 全文读取；
    /// 关闭会话时缓存清空，且不同仓库会话彼此隔离。
    @Test("已加载只读 Diff 销毁重建首帧直出且跨会话与关闭隔离")
    func recycledReadOnlyDiffReusesCacheAndIsolatesSessions() async throws {
        let (defaults, defaultsDirectory) = try Self.makeIsolatedDefaults([
            TextPreferences.syntaxColoringKey: true,
            TextPreferences.diffSyntaxColoringKey: true,
            DiffViewMode.preferenceKey: DiffViewMode.unified.rawValue,
        ])
        defer { try? FileManager.default.removeItem(at: defaultsDirectory) }

        let repoDirectory = try FileViewsTests.temporaryDirectory()
        let toolsDirectory = try FileViewsTests.temporaryDirectory()
        defer {
            try? FileManager.default.removeItem(at: repoDirectory)
            try? FileManager.default.removeItem(at: toolsDirectory)
        }

        let location = RepositoryLocation.local(path: repoDirectory.path)
        _ = try await FileViewsTests.initializeRepository(at: location)

        let logURL = toolsDirectory.appending(path: "git-calls.log")
        let runner = try Self.makeLoggingRunner(location: location, tools: toolsDirectory, logURL: logURL)

        let fileURL = repoDirectory.appending(path: "Sample.swift")
        try Data("let beforeValue = 1\nlet unchanged = 2\n".utf8).write(to: fileURL)
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-qm", "Initial commit"])

        try Data("let afterValue = 3\nlet unchanged = 2\n".utf8).write(to: fileURL)
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-qm", "Update sample"])

        let latestCommit = try await HistoryListTests.commit(at: 0, with: runner)

        let sessionA = RepositorySession(
            makeRunner: { _ in runner },
            loadStatus: { _ in try await runner.status() },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        sessionA.display(location)
        defer { sessionA.close() }

        // 先加载提交变更集与单文件补丁，再清空调用日志以精确统计 Diff 视图渲染触发的底层读取。
        sessionA.history.show(latestCommit, runner: runner)
        await until { !sessionA.history.isLoadingChanges && !sessionA.history.changes.isEmpty }

        sessionA.history.expandedPaths = ["Sample.swift"]
        sessionA.history.loadDiff("Sample.swift")
        await until { sessionA.history.diffs["Sample.swift"] != nil }
        await untilFinished { sessionA.history.activeTasks }

        try Data().write(to: logURL)

        let helper = DiffHeaderTests()
        let host = NSHostingView(
            rootView: RecyclingDetailHost(mounted: true, session: sessionA)
                .defaultAppStorage(defaults)
        )
        host.frame = NSRect(x: 0, y: 0, width: 760, height: 800)
        host.layoutSubtreeIfNeeded()

        await Self.waitForAddedColor("keyword", in: host)

        // 常规单文件走 Blob 快路径（cat-file），不走 --unified=100000 整文件重读。
        #expect(Self.syntaxLoadCount(in: logURL) == 1)
        #expect(Self.fullDiffShowCount(in: logURL) == 0)
        #expect(sessionA.readOnlyDiffCache.renderingCount == 1)

        // 模拟滚出视口回收后滑回重建：首帧即渲染正文，且不重复执行底层加载。
        host.rootView = RecyclingDetailHost(mounted: false, session: sessionA)
            .defaultAppStorage(defaults)
        await helper.settle(host)
        #expect(helper.descendants(DiffHunkTextContainer.self, in: host).isEmpty)

        host.rootView = RecyclingDetailHost(mounted: true, session: sessionA)
            .defaultAppStorage(defaults)
        host.layoutSubtreeIfNeeded()
        #expect(helper.descendants(DiffHunkTextContainer.self, in: host).first?.content != nil)

        await helper.settle(host)
        #expect(Self.syntaxLoadCount(in: logURL) == 1)

        // 另一独立会话拥有完全隔离的缓存实例，不受会话 A 已写入缓存影响。
        let sessionB = RepositorySession(
            makeRunner: { _ in runner },
            loadStatus: { _ in try await runner.status() },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        defer { sessionB.close() }

        #expect(sessionB.readOnlyDiffCache !== sessionA.readOnlyDiffCache)
        #expect(sessionB.readOnlyDiffCache.renderingCount == 0)

        // 关闭会话 A 时必须立即清空其只读 Diff 缓存。
        sessionA.close()
        #expect(sessionA.readOnlyDiffCache.renderingCount == 0)
        #expect(sessionA.readOnlyDiffCache.imageCount == 0)

        await sessionA.shutdown()
        await sessionB.shutdown()
    }

    /// LRU 条目上限、字节上限与单条超大跳过均按预期淘汰，并在命中时刷新最近使用顺序。
    @Test("文本与图片桶的 LRU 条目数、字节上限与超大单条跳过")
    func lruCapacityByteBudgetAndOversizeSkip() async throws {
        let diff = try Self.makeSampleDiff(oldLine: "let a = 1", newLine: "let a = 2")
        let entireFile = DiffEntireFile(read: { nil })
        let baseRendering = await DiffRendering(diff: diff, viewMode: .unified, entireFile: entireFile) {
            DiffSyntax(old: [[SyntaxSpan(length: 3, style: .keyword)]], new: [[]])
        }

        let unitBytes = baseRendering.estimatedBytes
        #expect(unitBytes > 0)

        let keyA = Self.makeRenderingKey(commit: "c1", path: "a.swift")
        let keyB = Self.makeRenderingKey(commit: "c2", path: "b.swift")
        let keyC = Self.makeRenderingKey(commit: "c3", path: "c.swift")

        // 1. 条目上限为 2：访问 A 后写入 C，应淘汰最久未使用的 B。
        let entryBounded = ReadOnlyDiffCache(
            maxRenderingEntries: 2,
            maxRenderingBytes: unitBytes * 10,
            maxSingleRenderingBytes: unitBytes * 10
        )

        entryBounded.storeRendering(baseRendering, for: keyA)
        entryBounded.storeRendering(baseRendering, for: keyB)
        #expect(entryBounded.rendering(for: keyA) != nil)

        entryBounded.storeRendering(baseRendering, for: keyC)
        #expect(entryBounded.renderingCount == 2)
        #expect(entryBounded.rendering(for: keyA) != nil)
        #expect(entryBounded.rendering(for: keyB) == nil)
        #expect(entryBounded.rendering(for: keyC) != nil)

        // 2. 字节上限仅够存 2 条：写入第 3 条按 LRU 淘汰最旧条目。
        let byteBounded = ReadOnlyDiffCache(
            maxRenderingEntries: 16,
            maxRenderingBytes: unitBytes * 2,
            maxSingleRenderingBytes: unitBytes * 2
        )

        byteBounded.storeRendering(baseRendering, for: keyA)
        byteBounded.storeRendering(baseRendering, for: keyB)
        byteBounded.storeRendering(baseRendering, for: keyC)
        #expect(byteBounded.renderingCount == 2)
        #expect(byteBounded.renderingBytes <= unitBytes * 2)
        #expect(byteBounded.rendering(for: keyA) == nil)

        // 3. 单条超出上限时跳过写入并清除同键旧值，不驱逐其他已缓存条目。
        let singleBounded = ReadOnlyDiffCache(
            maxRenderingEntries: 16,
            maxRenderingBytes: unitBytes * 10,
            maxSingleRenderingBytes: unitBytes - 1
        )

        singleBounded.storeRendering(baseRendering, for: keyA)
        #expect(singleBounded.renderingCount == 0)
        #expect(singleBounded.rendering(for: keyA) == nil)

        // 4. 图片桶同样遵守条目数、字节上限与单条超大跳过。
        let smallImage = try DecodedImage(Self.makePNGData(width: 2, height: 2))
        let largeImage = try DecodedImage(Self.makePNGData(width: 64, height: 64))
        let smallPair = ImageDiffPair(old: nil, new: smallImage)
        let largePair = ImageDiffPair(old: nil, new: largeImage)

        let imageCache = ReadOnlyDiffCache(
            maxImageEntries: 2,
            maxImageBytes: smallPair.estimatedBytes * 2,
            maxSingleImageBytes: largePair.estimatedBytes - 1
        )

        let imgA = ReadOnlyDiffCache.ImageKey(id: "img-a")
        let imgB = ReadOnlyDiffCache.ImageKey(id: "img-b")
        let imgC = ReadOnlyDiffCache.ImageKey(id: "img-c")

        imageCache.storeImage(smallPair, for: imgA)
        imageCache.storeImage(smallPair, for: imgB)
        #expect(imageCache.image(for: imgA) != nil)

        // 超大单条跳过，原有条目不受影响。
        imageCache.storeImage(largePair, for: imgC)
        #expect(imageCache.imageCount == 2)
        #expect(imageCache.image(for: imgC) == nil)

        // 写入第 3 条常规图片淘汰最久未用的 B。
        imageCache.storeImage(smallPair, for: imgC)
        #expect(imageCache.imageCount == 2)
        #expect(imageCache.image(for: imgA) != nil)
        #expect(imageCache.image(for: imgB) == nil)
        #expect(imageCache.image(for: imgC) != nil)

        imageCache.clear()
        #expect(imageCache.imageCount == 0)
        #expect(imageCache.imageBytes == 0)
    }

    /// 观察基准任意维度（提交、基准、路径、原路径、合并模式、补丁摘要、着色开关、阈值、忽略空白、显示整文件）变化时互不串缓存。
    @Test("观察基准各维度变更严格隔离缓存键")
    func renderingKeyIsolatesAllObservationDimensions() async throws {
        let diff = try Self.makeSampleDiff(oldLine: "let a = 1", newLine: "let a = 2")
        let entireFile = DiffEntireFile(read: { nil })
        let rendering = await DiffRendering(diff: diff, viewMode: .unified, entireFile: entireFile) { nil }

        let baseline = Self.makeRenderingKey()
        let cache = ReadOnlyDiffCache()
        cache.storeRendering(rendering, for: baseline)

        let variants: [ReadOnlyDiffCache.RenderingKey] = [
            Self.makeRenderingKey(commit: "commit-other"),
            Self.makeRenderingKey(base: "base-commit"),
            Self.makeRenderingKey(path: "other.swift"),
            Self.makeRenderingKey(originalPath: "renamed.swift"),
            Self.makeRenderingKey(mergeMode: .mergedFilePaths),
            Self.makeRenderingKey(patchDigest: Data([9, 8, 7])),
            Self.makeRenderingKey(syntaxEnabled: false),
            Self.makeRenderingKey(warningKilobytes: 512),
            Self.makeRenderingKey(ignoresWhitespace: true),
            Self.makeRenderingKey(showsEntireFile: true),
        ]

        #expect(cache.rendering(for: baseline) != nil)

        for variant in variants {
            #expect(variant != baseline)
            #expect(cache.rendering(for: variant) == nil)
        }
    }
}
