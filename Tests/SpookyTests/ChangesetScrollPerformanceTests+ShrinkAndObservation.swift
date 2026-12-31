import AppKit
import Foundation
import Observation
import SpookyDomain
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Observable Slots & Document Shrink

extension ChangesetScrollPerformanceTests {
    /// 仅由头部与文件行内部读取的可观察测试模型；外层宿主视图不读取其属性，以隔离 `updateNSView` 干扰。
    @MainActor
    @Observable
    final class ReactiveSlotModel {
        /// 头部是否处于加载状态。
        var isLoading = true

        /// 头部加载失败时的错误信息。
        var failureMessage: String? = nil

        /// 展开文件行内动态追加的额外文本行。
        var rowExtraLines: [String] = []
    }

    /// 供测试在 AppKit 视图树中定位特定 SwiftUI 分支渲染结果的轻量标记视图。
    private final class SlotTagNSView: NSView {
        /// 当前渲染分支的语义标记。
        var tagText: String

        /// 创建标记视图。
        ///
        /// - Parameter tagText: 分支标记文本。
        init(tagText: String) {
            self.tagText = tagText
            super.init(frame: NSRect(x: 0, y: 0, width: 1, height: 1))
        }

        /// 标记视图仅从代码构造。
        @available(*, unavailable)
        required init?(coder _: NSCoder) {
            fatalError("SlotTagNSView 仅从代码构造")
        }
    }

    /// 将 `SlotTagNSView` 嵌入 SwiftUI 分支的桥接视图。
    private struct SlotTagView: NSViewRepresentable {
        /// 当前分支标记文本。
        let tagText: String

        /// 创建底层标记视图。
        func makeNSView(context _: Context) -> SlotTagNSView {
            SlotTagNSView(tagText: tagText)
        }

        /// 同步最新分支标记文本。
        func updateNSView(_ view: SlotTagNSView, context _: Context) {
            view.tagText = tagText
        }
    }

    /// 外层不读取 `model` 任何属性的宿主视图：确保仅改变 `model` 属性时不会触发 `updateNSView`。
    private struct ReactiveSlotHost: View {
        /// 固定文件列表。
        let files: [CommitFileChange]

        /// 仅在头部与文件行槽位内部读取的可观察模型。
        let model: ReactiveSlotModel

        /// 文件行选区。
        @State
        private var selection = ChangesetFileSelection()

        /// 初始展开文件路径集合。
        @State
        private var expandedPaths: Set<String>

        /// 创建宿主视图。
        ///
        /// - Parameters:
        ///   - files: 固定文件列表。
        ///   - expandedPaths: 初始展开路径集合。
        ///   - model: 仅由槽位内部观察的模型。
        init(
            files: [CommitFileChange],
            expandedPaths: Set<String>,
            model: ReactiveSlotModel
        ) {
            self.files = files
            self.model = model
            _expandedPaths = State(initialValue: expandedPaths)
        }

        /// 仅向槽位闭包透传模型引用，不在外层读取模型属性。
        var body: some View {
            ChangesetFileList(
                files: files,
                selection: $selection,
                expandedPaths: $expandedPaths,
                loadDiff: { _ in },
                scrollIdentity: "reactive-slots"
            ) {
                VStack(alignment: .leading, spacing: 0) {
                    if model.isLoading {
                        HStack {
                            SlotTagView(tagText: "header-loading")
                                .frame(width: 1, height: 1)

                            Text("Loading Changeset")
                        }
                        .frame(height: 32)
                    }

                    if let failureMessage = model.failureMessage {
                        VStack(alignment: .leading, spacing: 8) {
                            SlotTagView(tagText: "header-failure")
                                .frame(width: 1, height: 1)

                            Text(failureMessage)
                            Text("Retry")
                        }
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .frame(height: 120)
                    }
                }
            } menu: { _ in
                EmptyView()
            } diff: { _ in
                VStack(alignment: .leading, spacing: 0) {
                    SlotTagView(tagText: "row-lines-\(model.rowExtraLines.count)")
                        .frame(width: 1, height: 1)

                    Text("Base Line")
                        .frame(height: 24)

                    ForEach(model.rowExtraLines, id: \.self) { line in
                        Text(line)
                            .frame(height: 24)
                    }
                }
            }
        }
    }

    /// 仅在测试内记录 `constrainBoundsRect` 调用次数的 `NSClipView` 子类，用于核验越界滚动期间不执行冗余双趟布局。
    private final class ConstrainCountingClipView: NSClipView {
        /// `constrainBoundsRect(_:)` 被调用的累计次数。
        var constrainCallCount = 0

        /// 记录一次夹紧边界查询并透传父类默认实现。
        override func constrainBoundsRect(_ proposedBounds: NSRect) -> NSRect {
            constrainCallCount += 1
            return super.constrainBoundsRect(proposedBounds)
        }
    }

    /// 头部与文件行宿主槽位在无外层 `updateNSView` 触发时，必须直接响应内部 `@Observable` 变化并重测高度。
    @Test("头部与文件行槽位直接追踪内部可观察状态变化并重测高度")
    func hostedSlotsObserveInternalObservableStateWithoutOuterUpdate() async throws {
        let helper = DiffHeaderTests()

        // 1. 空文件列表（首次加载变更集失败场景）：仅变更模型状态，头部自动从加载态切到错误态并增高。
        let emptyModel = ReactiveSlotModel()
        let emptyHost = NSHostingView(
            rootView: ReactiveSlotHost(files: [], expandedPaths: [], model: emptyModel)
        )
        let emptyWindow = Self.makeWindow(hosting: emptyHost, size: NSSize(width: 640, height: 420))
        defer { emptyWindow.close() }
        await helper.settle(emptyHost)

        let emptyDocument = try #require(helper.descendants(ChangesetDocumentView.self, in: emptyHost).first)
        let initialHeaderHeight = emptyDocument.measuredHeaderHeight

        #expect(helper.descendants(SlotTagNSView.self, in: emptyHost).contains { $0.tagText == "header-loading" })
        #expect(!helper.descendants(SlotTagNSView.self, in: emptyHost).contains { $0.tagText == "header-failure" })
        #expect(initialHeaderHeight >= 30)
        #expect(initialHeaderHeight < 60)

        emptyModel.isLoading = false
        emptyModel.failureMessage = "load failed"

        await helper.settle(emptyHost)

        #expect(!helper.descendants(SlotTagNSView.self, in: emptyHost).contains { $0.tagText == "header-loading" })
        #expect(helper.descendants(SlotTagNSView.self, in: emptyHost).contains { $0.tagText == "header-failure" })
        #expect(emptyDocument.measuredHeaderHeight >= 115)
        #expect(emptyDocument.measuredHeaderHeight > initialHeaderHeight + 60)

        // 2. 固定展开文件列表：修改头部与行内 `@Observable` 属性时自动刷新并重测位置与行高。
        let rowModel = ReactiveSlotModel()
        let file = CommitFileChange(
            path: "a.swift",
            originalPath: nil,
            status: "M",
            additions: 1,
            deletions: 0
        )
        let rowHost = NSHostingView(
            rootView: ReactiveSlotHost(files: [file], expandedPaths: ["a.swift"], model: rowModel)
        )
        let rowWindow = Self.makeWindow(hosting: rowHost, size: NSSize(width: 640, height: 420))
        defer { rowWindow.close() }
        await helper.settle(rowHost)

        let rowDocument = try #require(helper.descendants(ChangesetDocumentView.self, in: rowHost).first)
        let initialRowMinY = try #require(rowDocument.slotFrames.first(where: { $0.filePath == "a.swift" })?.minY)
        let initialRowHeight = try #require(rowDocument.measuredHeights["a.swift"]?.expandedHeight)

        #expect(helper.descendants(SlotTagNSView.self, in: rowHost).contains { $0.tagText == "row-lines-0" })

        rowModel.isLoading = false
        rowModel.failureMessage = "load failed"
        rowModel.rowExtraLines = ["Line 1", "Line 2", "Line 3", "Line 4", "Line 5"]

        await helper.settle(rowHost)

        let updatedRowMinY = try #require(rowDocument.slotFrames.first(where: { $0.filePath == "a.swift" })?.minY)
        let updatedRowHeight = try #require(rowDocument.measuredHeights["a.swift"]?.expandedHeight)
        #expect(helper.descendants(SlotTagNSView.self, in: rowHost).contains { $0.tagText == "header-failure" })
        #expect(helper.descendants(SlotTagNSView.self, in: rowHost).contains { $0.tagText == "row-lines-5" })
        #expect(updatedRowMinY > initialRowMinY + 60)
        #expect(updatedRowHeight > initialRowHeight + 100)

        try await verifyDirectRowBuilderObservation(helper: helper)
    }

    /// 直接经 `ChangesetDocumentConfiguration.makeRowView` 顶层读取 `@Observable` 时，
    /// 仅依赖 `HostedSlotView.body` 的观察机制即可响应状态变更并重测行高。
    private func verifyDirectRowBuilderObservation(helper: DiffHeaderTests) async throws {
        let model = ReactiveSlotModel()
        let file = CommitFileChange(
            path: "top-level.swift",
            originalPath: nil,
            status: "M",
            additions: 1,
            deletions: 0
        )

        let scrollView = ChangesetScrollView(frame: NSRect(x: 0, y: 0, width: 640, height: 420))
        let document = ChangesetDocumentView()
        scrollView.documentView = document

        let configuration = ChangesetDocumentConfiguration(
            scrollIdentity: "direct-row-builder",
            files: [file],
            selection: ChangesetFileSelection(),
            expandedPaths: ["top-level.swift"],
            environment: EnvironmentValues(),
            makeHeaderView: { AnyView(EmptyView()) },
            makeRowView: { _, _, _ in
                let lineCount = model.rowExtraLines.count
                return AnyView(
                    VStack(alignment: .leading, spacing: 0) {
                        SlotTagView(tagText: "direct-row-\(lineCount)")
                            .frame(width: 1, height: 1)

                        Color.clear
                            .frame(height: CGFloat(30 + lineCount * 20))
                    }
                )
            },
            onSelectionChange: { _ in },
            onPriorityChange: nil
        )

        document.apply(configuration)
        let window = Self.makeWindow(hosting: scrollView, size: NSSize(width: 640, height: 420))
        defer { window.close() }
        await helper.settle(scrollView)

        let initialHeight = try #require(document.measuredHeights["top-level.swift"]?.expandedHeight)
        #expect(helper.descendants(SlotTagNSView.self, in: scrollView).contains { $0.tagText == "direct-row-0" })

        model.rowExtraLines = ["A", "B", "C", "D"]
        await helper.settle(scrollView)

        let updatedHeight = try #require(document.measuredHeights["top-level.swift"]?.expandedHeight)
        #expect(helper.descendants(SlotTagNSView.self, in: scrollView).contains { $0.tagText == "direct-row-4" })
        #expect(updatedHeight >= initialHeight + 75)
    }

    /// 长列表滚到底部后因过滤大幅收缩（旧锚点消失）或全部折叠时，滚动原点夹紧回合法区间且当前视口内行当帧同步挂载零白屏。
    @Test("文档底部过滤收缩与全部折叠后滚动夹紧且可见行当帧同步挂载")
    func documentShrinkFromBottomClampsScrollAndMountsVisibleRowsImmediately() async throws {
        let (defaults, defaultsDirectory) = try ReadOnlyDiffCacheTests.makeIsolatedDefaults([
            TextPreferences.syntaxColoringKey: false,
            TextPreferences.diffSyntaxColoringKey: false,
            DiffViewMode.preferenceKey: DiffViewMode.unified.rawValue,
        ])
        defer { try? FileManager.default.removeItem(at: defaultsDirectory) }

        let settings = AppSettingsStore(settings: EngineSettingsStore(persistence: InMemoryPersistence()))
        let cache = ReadOnlyDiffCache()
        let helper = DiffHeaderTests()

        try await verifyFilterShrinkFromBottom(
            defaults: defaults,
            settings: settings,
            cache: cache,
            helper: helper
        )

        try await verifyCollapseAllShrinkFromBottom(
            fileCount: 40,
            defaults: defaults,
            settings: settings,
            cache: cache,
            helper: helper
        )

        try await verifyCollapseAllShrinkFromBottom(
            fileCount: 10,
            defaults: defaults,
            settings: settings,
            cache: cache,
            helper: helper
        )
    }

    /// 验证 120 个文件滚到底部后过滤收缩为前 3 个文件（旧底部锚点消失）时当帧零白屏。
    private func verifyFilterShrinkFromBottom(
        defaults: UserDefaults,
        settings: AppSettingsStore,
        cache: ReadOnlyDiffCache,
        helper: DiffHeaderTests
    ) async throws {
        let manyFiles = (0 ..< 120).map { index in
            CommitFileChange(
                path: String(format: "file-%03d.txt", index),
                originalPath: nil,
                status: "M",
                additions: 1,
                deletions: 1
            )
        }

        let model = DynamicChangesetModel(
            scrollIdentity: "shrink-filter",
            files: manyFiles,
            expandedPaths: [],
            diffs: [:]
        )

        let host = NSHostingView(
            rootView: DynamicChangesetHost(model: model)
                .defaultAppStorage(defaults)
                .environment(\.appSettings, settings)
                .environment(\.readOnlyDiffCache, cache)
        )
        let window = Self.makeWindow(hosting: host, size: NSSize(width: 720, height: 420))
        defer { window.close() }
        await helper.settle(host)

        let scrollView = try #require(helper.descendants(NSScrollView.self, in: host).first)
        let document = try #require(scrollView.documentView as? ChangesetDocumentView)

        Self.scroll(scrollView, toTopOffset: Self.maximumTopOffset(in: scrollView))
        await helper.settle(host)
        Self.scroll(scrollView, toTopOffset: Self.maximumTopOffset(in: scrollView))
        await helper.settle(host)

        #expect(Self.currentTopOffset(in: scrollView) > 2000)
        #expect(document.rowHosts["file-000.txt"] == nil)

        model.files = Array(manyFiles.prefix(3))
        await helper.settle(host)

        #expect(Self.currentTopOffset(in: scrollView) <= Self.maximumTopOffset(in: scrollView) + 0.5)
        #expect(Self.currentTopOffset(in: scrollView) < 1)
        #expect(document.rowHosts.count == 3)
        #expect(Set(document.rowHosts.keys) == ["file-000.txt", "file-001.txt", "file-002.txt"])
    }

    /// 验证滚到底部展开多行后一次性全部折叠（Collapse All）时滚动夹紧且所有可见行同步挂载。
    private func verifyCollapseAllShrinkFromBottom(
        fileCount: Int,
        defaults: UserDefaults,
        settings: AppSettingsStore,
        cache: ReadOnlyDiffCache,
        helper: DiffHeaderTests
    ) async throws {
        let files = (0 ..< fileCount).map { index in
            CommitFileChange(
                path: String(format: "collapse-%02d.txt", index),
                originalPath: nil,
                status: "M",
                additions: 14,
                deletions: 14
            )
        }

        var diffs: [String: CommitDiff] = [:]

        for file in files {
            diffs[file.path] = try Self.makeMultiLineCommitDiff(path: file.path, lineCount: 14)
        }

        let model = DynamicChangesetModel(
            scrollIdentity: "shrink-collapse-\(fileCount)",
            files: files,
            expandedPaths: Set(files.map(\.path)),
            diffs: diffs
        )

        let host = NSHostingView(
            rootView: DynamicChangesetHost(model: model)
                .defaultAppStorage(defaults)
                .environment(\.appSettings, settings)
                .environment(\.readOnlyDiffCache, cache)
        )
        let window = Self.makeWindow(hosting: host, size: NSSize(width: 720, height: 420))
        defer { window.close() }
        await helper.settle(host)

        let scrollView = try #require(helper.descendants(NSScrollView.self, in: host).first)
        let document = try #require(scrollView.documentView as? ChangesetDocumentView)

        Self.scroll(scrollView, toTopOffset: Self.maximumTopOffset(in: scrollView))
        await helper.settle(host)
        Self.scroll(scrollView, toTopOffset: Self.maximumTopOffset(in: scrollView))
        await helper.settle(host)

        #expect(Self.currentTopOffset(in: scrollView) > 1000)

        model.expandedPaths = []
        await helper.settle(host)

        let finalOffset = Self.currentTopOffset(in: scrollView)
        let maxOffset = Self.maximumTopOffset(in: scrollView)
        let visibleRect = scrollView.documentVisibleRect
        let visibleFilePaths = document.slotFrames.compactMap { slot -> String? in
            guard let path = slot.filePath else {
                return nil
            }

            return slot.maxY > visibleRect.minY && slot.minY < visibleRect.maxY ? path : nil
        }

        #expect(finalOffset <= maxOffset + 0.5)
        #expect(!visibleFilePaths.isEmpty)

        for path in visibleFilePaths {
            #expect(document.rowHosts[path] != nil)
        }
    }

    /// 触控板弹性越界期间：顶部与底部越界滚动均只执行单趟布局；顶部负偏移不因下方行收缩被误夹紧归零；
    /// 底部越界在未收缩时保持原位且挂载可见行，仅当文档收缩使底部越界超出新最大可达上界时才夹紧回新上界。
    @Test("弹性越界时单趟布局且顶部不被下方收缩误夹紧、底部仅在收缩超界时夹紧")
    func rubberBandOverscrollPreservesTopAndClampsBottomOnlyOnShrink() async throws {
        let helper = DiffHeaderTests()
        let files = (0 ..< 8).map { index in
            CommitFileChange(
                path: String(format: "rubber-%02d.txt", index),
                originalPath: nil,
                status: "M",
                additions: 1,
                deletions: 0
            )
        }
        let allExpanded = Set(files.map(\.path))
        var rowHeights = Dictionary(uniqueKeysWithValues: files.map { ($0.path, CGFloat(120)) })

        let scrollView = ChangesetScrollView(frame: NSRect(x: 0, y: 0, width: 640, height: 420))
        let clipView = ConstrainCountingClipView(frame: scrollView.bounds)
        scrollView.contentView = clipView
        let document = ChangesetDocumentView()
        scrollView.documentView = document

        func makeConfiguration() -> ChangesetDocumentConfiguration {
            let snapshotHeights = rowHeights

            return ChangesetDocumentConfiguration(
                scrollIdentity: "rubber-band-overscroll",
                files: files,
                selection: ChangesetFileSelection(),
                expandedPaths: allExpanded,
                environment: EnvironmentValues(),
                makeHeaderView: {
                    AnyView(Color.clear.frame(height: 60))
                },
                makeRowView: { file, _, _ in
                    let height = snapshotHeights[file.path] ?? 120
                    return AnyView(Color.clear.frame(height: height))
                },
                onSelectionChange: { _ in },
                onPriorityChange: nil
            )
        }

        document.apply(makeConfiguration())
        let window = Self.makeWindow(hosting: scrollView, size: NSSize(width: 640, height: 420))
        defer { window.close() }
        await helper.settle(scrollView)

        // 1. 顶部弹性越界（origin.y = -32）：单趟完成布局，不触发冗余第二趟挂载。
        let topOverscrollY: CGFloat = -32
        clipView.scroll(to: NSPoint(x: 0, y: topOverscrollY))
        #expect(clipView.bounds.origin.y == topOverscrollY)

        clipView.constrainCallCount = 0
        document.needsLayout = true
        document.layoutSubtreeIfNeeded()

        #expect(clipView.constrainCallCount == 1)
        #expect(clipView.bounds.origin.y == topOverscrollY)

        // 2. 顶部弹性越界期间收缩视口下方已挂载文件行：文档总高度收缩时不得把顶部越界误夹回 0。
        rowHeights["rubber-03.txt"] = 40
        document.apply(makeConfiguration())
        document.layoutSubtreeIfNeeded()

        #expect(clipView.bounds.origin.y == topOverscrollY)
        #expect(document.rowHosts["rubber-00.txt"] != nil)

        // 3. 滚到底部后向上拉出底部弹性越界：文档未收缩时单趟布局、保持越界原点且底部可见行正常挂载。
        Self.scroll(scrollView, toTopOffset: Self.maximumTopOffset(in: scrollView))
        await helper.settle(scrollView)

        let maxBeforeShrink = Self.maximumTopOffset(in: scrollView)
        let bottomOverscrollY = maxBeforeShrink + 32
        clipView.scroll(to: NSPoint(x: 0, y: bottomOverscrollY))
        #expect(clipView.bounds.origin.y == bottomOverscrollY)

        clipView.constrainCallCount = 0
        document.needsLayout = true
        document.layoutSubtreeIfNeeded()

        #expect(clipView.constrainCallCount == 1)
        #expect(clipView.bounds.origin.y == bottomOverscrollY)
        #expect(document.rowHosts["rubber-07.txt"] != nil)

        // 4. 底部弹性越界期间文档内容收缩：原点超出新最大可达上界时夹紧回新上界，可见行保持挂载。
        rowHeights["rubber-07.txt"] = 40
        document.apply(makeConfiguration())
        document.layoutSubtreeIfNeeded()

        let maxAfterShrink = Self.maximumTopOffset(in: scrollView)
        #expect(maxAfterShrink < maxBeforeShrink - 40)
        #expect(abs(clipView.bounds.origin.y - maxAfterShrink) < 0.5)
        #expect(document.rowHosts["rubber-07.txt"] != nil)
    }
}
