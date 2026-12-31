import AppKit
import Foundation
import Observation
import SpookyDomain
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - ChangesetScrollPerformanceTests

/// 变更集列表滚动锚点、动态增高补偿与视口性能行为测试。
@MainActor
@Suite(.serialized)
struct ChangesetScrollPerformanceTests {
    /// 用于驱动变更集动态补丁加载的可观察状态容器。
    @MainActor
    @Observable
    final class DynamicChangesetModel {
        /// 当前变更集滚动身份标识。
        var scrollIdentity: String

        /// 变更集中的全部文件。
        var files: [CommitFileChange]

        /// 当前文件行选区。
        var selection = ChangesetFileSelection()

        /// 当前展开的文件路径集合。
        var expandedPaths: Set<String>

        /// 已加载完成的单文件补丁映射。
        var diffs: [String: CommitDiff]

        /// 创建动态变更集测试模型。
        ///
        /// - Parameters:
        ///   - scrollIdentity: 滚动身份标识。
        ///   - files: 变更集文件列表。
        ///   - expandedPaths: 初始展开的文件路径集合。
        ///   - diffs: 初始已加载的补丁映射。
        init(
            scrollIdentity: String = "commit-scroll",
            files: [CommitFileChange],
            expandedPaths: Set<String>,
            diffs: [String: CommitDiff]
        ) {
            self.scrollIdentity = scrollIdentity
            self.files = files
            self.expandedPaths = expandedPaths
            self.diffs = diffs
        }
    }

    /// 挂在文件行头上的轻量探测视图，用于在任意底层容器实现中精确定位该行的屏幕坐标。
    final class RowProbeNSView: NSView {
        /// 对应的文件路径标识。
        var path: String

        /// 创建行坐标探测视图。
        ///
        /// - Parameter path: 文件路径。
        init(path: String) {
            self.path = path
            super.init(frame: NSRect(x: 0, y: 0, width: 1, height: 1))
        }

        /// 探测视图仅从代码构造。
        @available(*, unavailable)
        required init?(coder _: NSCoder) {
            fatalError("探测视图仅从代码构造")
        }
    }

    /// 将 `RowProbeNSView` 嵌入 SwiftUI 行头右侧徽标区的桥接视图。
    struct RowProbeView: NSViewRepresentable {
        /// 对应的文件路径标识。
        let path: String

        /// 创建底层探测视图。
        func makeNSView(context _: Context) -> RowProbeNSView {
            RowProbeNSView(path: path)
        }

        /// 同步最新文件路径标识。
        func updateNSView(_ view: RowProbeNSView, context _: Context) {
            view.path = path
        }
    }

    /// 承载 `ChangesetFileList` 与真实 `ReadOnlyFileDiffView` 的测试宿主视图。
    struct DynamicChangesetHost: View {
        /// 驱动文件列表与补丁状态的模型。
        @Bindable
        var model: DynamicChangesetModel

        /// 按路径统计底层整文件 / 语法加载调用次数的可选计数器映射。
        var counters: [String: ReadOnlyDiffCacheTests.InvocationCounter] = [:]

        /// 渲染头部与可动态加载多行补丁的文件列表。
        var body: some View {
            ChangesetFileList(
                files: model.files,
                selection: $model.selection,
                expandedPaths: $model.expandedPaths,
                loadDiff: { _ in },
                scrollIdentity: model.scrollIdentity
            ) {
                Text("Commit Header")
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .frame(height: 60)
            } menu: { _ in
                EmptyView()
            } diff: { file in
                if let commitDiff = model.diffs[file.path] {
                    let counter = counters[file.path]
                    let source = CommitFileDiffSource(
                        commit: model.scrollIdentity,
                        file: file,
                        fullDiffLoader: { _, _ in
                            counter?.increment()
                            return commitDiff
                        },
                        imageLoader: { _ in DiffImageContents(old: nil, new: nil) }
                    )

                    ReadOnlyFileDiffView(result: commitDiff, source: source) { }
                } else {
                    ChangesetDiffLoadingView()
                }
            } badge: { file in
                RowProbeView(path: file.path)
                    .frame(width: 1, height: 1)
            }
        }
    }

    /// 字体与系统颜色测量依赖已初始化的 AppKit 应用环境。
    init() {
        _ = NSApplication.shared
    }

    /// 慢速上滑时，上方或跨越视口顶边的未加载文件突然加载多行真实 Diff 导致高度突增，
    /// 视口内下方可见基准行相对视口顶边的屏幕 Y 坐标偏移必须小于 1 pt。
    @Test("上滑时上方未加载文件突增高度不引起视口基准行跳动")
    func upwardScrollUpperCellGrowthKeepsAnchorStable() async throws {
        let (defaults, defaultsDirectory) = try ReadOnlyDiffCacheTests.makeIsolatedDefaults([
            TextPreferences.syntaxColoringKey: false,
            TextPreferences.diffSyntaxColoringKey: false,
            DiffViewMode.preferenceKey: DiffViewMode.unified.rawValue,
        ])
        defer { try? FileManager.default.removeItem(at: defaultsDirectory) }

        let files = (0 ..< 20).map { index in
            CommitFileChange(
                path: String(format: "file-%02d.txt", index),
                originalPath: nil,
                status: "M",
                additions: 12,
                deletions: 12
            )
        }

        // 底部文件预先加载真实多行 Diff，中上部文件保持未加载占位态。
        var initialDiffs: [String: CommitDiff] = [:]

        for index in 15 ..< 20 {
            let path = files[index].path
            initialDiffs[path] = try Self.makeMultiLineCommitDiff(path: path, lineCount: 6)
        }

        let model = DynamicChangesetModel(
            files: files,
            expandedPaths: Set(files.map(\.path)),
            diffs: initialDiffs
        )

        let settings = AppSettingsStore(settings: EngineSettingsStore(persistence: InMemoryPersistence()))
        let cache = ReadOnlyDiffCache()
        let helper = DiffHeaderTests()

        let host = NSHostingView(
            rootView: DynamicChangesetHost(model: model)
                .defaultAppStorage(defaults)
                .environment(\.appSettings, settings)
                .environment(\.readOnlyDiffCache, cache)
        )
        let window = Self.makeWindow(hosting: host, size: NSSize(width: 720, height: 560))
        defer { window.close() }
        await helper.settle(host)

        let scrollView = try #require(helper.descendants(NSScrollView.self, in: host).first)

        // 先快速定位到底部区域（跳过中上部未加载文件），再分段上滑直到基准行 file-15.txt 清晰可见。
        Self.scroll(scrollView, toTopOffset: Self.maximumTopOffset(in: scrollView))
        await helper.settle(host)
        Self.scroll(scrollView, toTopOffset: Self.maximumTopOffset(in: scrollView))
        await helper.settle(host)

        let benchmarkPath = "file-15.txt"
        var topOffset = Self.currentTopOffset(in: scrollView)
        var benchmarkProbe = helper.descendants(RowProbeNSView.self, in: host).first { $0.path == benchmarkPath }

        while benchmarkProbe == nil, topOffset > 0 {
            topOffset = max(0, topOffset - 120)
            Self.scroll(scrollView, toTopOffset: topOffset)
            await helper.settle(host)
            benchmarkProbe = helper.descendants(RowProbeNSView.self, in: host).first { $0.path == benchmarkPath }
        }

        let initialBenchmark = try #require(benchmarkProbe)
        let benchmarkDocumentY = Self.documentTopOffset(of: initialBenchmark, in: scrollView)

        // 将视口定位在基准行上方 40 pt，使未加载的 file-14.txt 跨越视口顶边，基准行清晰可见。
        Self.scroll(scrollView, toTopOffset: max(0, benchmarkDocumentY - 40))
        await helper.settle(host)

        let visibleBenchmark = try #require(
            helper.descendants(RowProbeNSView.self, in: host).first(where: { $0.path == benchmarkPath })
        )
        let beforeY = Self.viewportTopY(of: visibleBenchmark, in: scrollView)

        #expect(beforeY > 10)
        #expect(beforeY < scrollView.bounds.height - 20)

        // 确定性加载跨越视口顶边的未加载文件（file-14.txt）的多行真实 Diff，使其高度从占位态突增。
        model.diffs["file-14.txt"] = try Self.makeMultiLineCommitDiff(path: "file-14.txt", lineCount: 10)
        await helper.settle(host)

        let afterProbe = try #require(
            helper.descendants(RowProbeNSView.self, in: host).first(where: { $0.path == benchmarkPath })
        )
        let afterY = Self.viewportTopY(of: afterProbe, in: scrollView)

        #expect(abs(afterY - beforeY) < 1)
    }
}

// MARK: - Helpers

extension ChangesetScrollPerformanceTests {
    /// 生成指定修改行数的真实单文件 `CommitDiff`。
    static func makeMultiLineCommitDiff(path: String, lineCount: Int) throws -> CommitDiff {
        let deletions = (1 ... lineCount).map { "-old line \($0) in \(path)" }.joined(separator: "\n")
        let additions = (1 ... lineCount).map { "+new line \($0) in \(path)" }.joined(separator: "\n")
        let patch = Data("""
            diff --git a/\(path) b/\(path)
            --- a/\(path)
            +++ b/\(path)
            @@ -1,\(lineCount) +1,\(lineCount) @@
            \(deletions)
            \(additions)

            """.utf8)

        let diff = try RepositoryDiff(patch: patch)
        return CommitDiff(byteCount: patch.count, diff: diff, onlyWhitespaceChanges: false)
    }

    /// 在透明测试窗口中承载指定视图并完成首次排版。
    static func makeWindow(hosting view: NSView, size: NSSize) -> NSWindow {
        let window = NSWindow(
            contentRect: NSRect(origin: .zero, size: size),
            styleMask: [.titled, .resizable],
            backing: .buffered,
            defer: false
        )
        window.isReleasedWhenClosed = false
        view.frame = NSRect(origin: .zero, size: size)
        window.contentView = view
        window.layoutIfNeeded()
        return window
    }

    /// 读取滚动容器当前的自上而下顶部偏移。
    static func currentTopOffset(in scrollView: NSScrollView) -> CGFloat {
        let clipView = scrollView.contentView

        if clipView.isFlipped {
            return clipView.bounds.minY
        }

        let documentHeight = scrollView.documentView?.bounds.height ?? 0
        return max(0, documentHeight - clipView.bounds.maxY)
    }

    /// 计算滚动容器可滚到的最大顶部偏移（以自上而下的逻辑距离计）。
    static func maximumTopOffset(in scrollView: NSScrollView) -> CGFloat {
        let documentHeight = scrollView.documentView?.bounds.height ?? 0
        let viewportHeight = scrollView.contentView.bounds.height
        return max(0, documentHeight - viewportHeight)
    }

    /// 将滚动容器滚到指定的自上而下顶部偏移。
    static func scroll(_ scrollView: NSScrollView, toTopOffset topOffset: CGFloat) {
        let clipView = scrollView.contentView
        let maxOffset = maximumTopOffset(in: scrollView)
        let clamped = min(max(0, topOffset), maxOffset)
        let targetY: CGFloat

        if clipView.isFlipped {
            targetY = clamped
        } else {
            let documentHeight = scrollView.documentView?.bounds.height ?? 0
            targetY = max(0, documentHeight - clipView.bounds.height - clamped)
        }

        clipView.scroll(to: NSPoint(x: 0, y: targetY))
        scrollView.reflectScrolledClipView(clipView)
    }

    /// 计算视图顶边在文档中的自上而下偏移。
    static func documentTopOffset(of view: NSView, in scrollView: NSScrollView) -> CGFloat {
        guard let documentView = scrollView.documentView else {
            return 0
        }

        let rect = view.convert(view.bounds, to: documentView)
        return documentView.isFlipped ? rect.minY : documentView.bounds.height - rect.maxY
    }

    /// 计算视图顶边相对滚动视口顶边的屏幕 Y 偏移。
    static func viewportTopY(of view: NSView, in scrollView: NSScrollView) -> CGFloat {
        let clipView = scrollView.contentView
        let rect = view.convert(view.bounds, to: clipView)

        if clipView.isFlipped {
            return rect.minY - clipView.bounds.minY
        }

        return clipView.bounds.maxY - rect.maxY
    }
}
