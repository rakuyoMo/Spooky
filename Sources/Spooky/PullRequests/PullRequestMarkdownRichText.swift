import AppKit
import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - PullRequestMarkdownRichText

/// 只读可框选的原生富文本视图：封装 TextKit 1 `NSTextView`，支持自由选词、原生链接与行内图片异步加载。
struct PullRequestMarkdownRichText: NSViewRepresentable {
    /// 行内 AST 节点列表。
    let inlines: [MarkdownInline]

    /// 基础字体。
    var baseFont = PullRequestMarkdown.Style.body

    /// 基础文字颜色。
    var baseColor = NSColor.labelColor

    /// 段落文本对齐方式。
    var alignment = NSTextAlignment.natural

    /// 托管服务客户端，供同主机私有行内图片拉取参考。
    var imageClient: HostingClient? = nil

    /// 未指定有限提议宽度时的自然最大宽度上限；仅表格单元格显式限制为 360 pt，正文流不设限。
    var idealMaxWidth: CGFloat? = nil

    /// 行内图片加载完成导致尺寸变化时的回调。
    var onHeightChange: (() -> Void)? = nil

    /// 视图销毁时取消未完成的行内图片请求。
    static func dismantleNSView(_: NSTextView, coordinator: Coordinator) {
        coordinator.imageTask?.cancel()
        coordinator.imageTask = nil
    }

    /// 创建协调器，管理图片异步任务与文本渲染缓存键。
    func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    /// 创建基于 TextKit 1 的只读 `NSTextView`。
    func makeNSView(context: Context) -> NSTextView {
        let view = NSTextView(usingTextLayoutManager: false)
        view.isEditable = false
        view.isSelectable = true
        view.allowsUndo = false
        view.drawsBackground = false
        view.usesFindBar = false
        view.usesFontPanel = false
        view.usesInspectorBar = false
        view.isContinuousSpellCheckingEnabled = false
        view.isAutomaticSpellingCorrectionEnabled = false
        view.isVerticallyResizable = false
        view.isHorizontallyResizable = false
        view.textContainerInset = .zero
        view.textContainer?.lineFragmentPadding = 0
        view.textContainer?.widthTracksTextView = true
        view.textContainer?.heightTracksTextView = false
        view.textContainer?.containerSize = NSSize(width: 0, height: CGFloat.greatestFiniteMagnitude)
        view.delegate = context.coordinator
        return view
    }

    /// 在行内节点、样式或已缓存图片变化时刷新富文本内容，不打断已有选区。
    func updateNSView(_ view: NSTextView, context: Context) {
        let coordinator = context.coordinator
        coordinator.onHeightChange = onHeightChange

        let configuration = currentConfiguration
        coordinator.currentConfiguration = configuration

        let urls = coordinator.imageURLs(for: inlines)
        let resolved = coordinator.resolvedString(for: configuration, imageURLs: urls)

        if coordinator.signature != resolved.signature {
            coordinator.signature = resolved.signature
            view.textStorage?.setAttributedString(resolved.string)
        }

        // 确保文本容器宽度与视图实际宽度同步，避免沿用旧宽度折行
        if
            view.bounds.width > 0,
            let container = view.textContainer,
            container.containerSize.width != view.bounds.width
        {
            container.containerSize.width = view.bounds.width
        }

        scheduleMissingInlineImages(urls: urls, in: view, coordinator: coordinator)
    }

    /// 按给出宽度或受限自然宽度测算精准尺寸；正文流在最小 / 最大探测下不被 360 pt 锁死。
    func sizeThatFits(_ proposal: ProposedViewSize, nsView _: NSTextView, context: Context) -> CGSize? {
        let coordinator = context.coordinator
        let urls = coordinator.imageURLs(for: inlines)
        let resolved = coordinator.resolvedString(for: currentConfiguration, imageURLs: urls)

        if let width = proposal.width {
            // 有限正宽度：命中缓存直接返回，否则按该宽度做精确 TextKit 排版并缓存
            if width.isFinite, width > 0 {
                if
                    let cached = coordinator.lastMeasured,
                    cached.signature == resolved.signature,
                    cached.width == width
                {
                    return CGSize(width: width, height: max(1, cached.height))
                }

                let height = PullRequestMarkdown.height(of: resolved.string, width: width)
                coordinator.lastMeasured = (resolved.signature, width, height)
                return CGSize(width: width, height: max(1, height))
            }

            // 最小宽度探测（如 HStack 的 ProposedViewSize.zero）：返回弹性零宽，不触发 360 pt 刚性宽
            if width <= 0 {
                return CGSize(width: 0, height: max(1, ceil(baseFont.pointSize * 1.2)))
            }

            // 无穷宽度探测（如 HStack 的 ProposedViewSize.infinity）：按可选上限测算并缓存有限自然尺寸
            let maxWidth = idealMaxWidth ?? .greatestFiniteMagnitude
            return measuredNaturalSize(for: resolved, maxWidth: maxWidth, coordinator: coordinator)
        }

        // 未指定宽度（如表格横向滚动区）：表格单元格受 idealMaxWidth 限制，正文流按自然宽排版并缓存
        let maxWidth = idealMaxWidth ?? .greatestFiniteMagnitude
        return measuredNaturalSize(for: resolved, maxWidth: maxWidth, coordinator: coordinator)
    }
}

// MARK: PullRequestMarkdownRichText.Coordinator

extension PullRequestMarkdownRichText {
    /// 缓存行内富文本签名、已加载行内图片与异步任务。
    @MainActor
    final class Coordinator: NSObject, NSTextViewDelegate {
        /// 当前渲染所需的完整输入参数，供异步图片回填后重绘使用。
        struct Configuration {
            /// 行内 AST。
            let inlines: [MarkdownInline]

            /// 基础字体。
            let baseFont: NSFont

            /// 基础文字颜色。
            let baseColor: NSColor

            /// 文本对齐方式。
            let alignment: NSTextAlignment
        }

        /// 用于跳过重复更新的状态签名。
        struct Signature: Equatable {
            /// 行内 AST。
            let inlines: [MarkdownInline]

            /// 字体名称。
            let fontName: String

            /// 字号。
            let fontSize: CGFloat

            /// 文字颜色。
            let color: NSColor

            /// 文本对齐。
            let alignment: NSTextAlignment

            /// 已就绪的行内图片键集合。
            let loadedURLs: Set<String>
        }

        /// 上次写入 `NSTextStorage` 的内容签名。
        var signature: Signature? = nil

        /// 最近一次按 AST 节点提取的行内图片 URL 缓存，避免 `sizeThatFits` 重复递归遍历。
        var cachedImageURLs: (inlines: [MarkdownInline], urls: [String])? = nil

        /// 最近一次按签名构建的富文本缓存，避免 `sizeThatFits` 多次探测反复重建。
        var cachedAttributedString: (signature: Signature, string: NSAttributedString)? = nil

        /// 最近一次有限宽度下的高度测算缓存，加速多遍布局。
        var lastMeasured: (signature: Signature, width: CGFloat, height: CGFloat)? = nil

        /// 最近一次无界或最大宽度上限下的自然尺寸测算缓存，避免重复创建 TextKit 排版对象。
        var lastNaturalMeasured: (signature: Signature, maxWidth: CGFloat, size: CGSize)? = nil

        /// 最新渲染配置。
        var currentConfiguration = Configuration(
            inlines: [],
            baseFont: PullRequestMarkdown.Style.body,
            baseColor: .labelColor,
            alignment: .natural
        )

        /// 已加载到内存的行内图片，按原文 URL 索引。
        var images: [String: NSImage] = [:]

        /// 当前正在拉取的行内图片集合，避免重复启动任务。
        var requestedURLs: Set<String> = []

        /// 在途的行内图片异步加载任务。
        var imageTask: Task<Void, Never>? = nil

        /// 图片加载完成后触发的高度重算回调。
        var onHeightChange: (() -> Void)? = nil

        /// 返回行内 AST 中的全部图片 URL；仅在 `inlines` 变化时重新遍历 AST。
        func imageURLs(for inlines: [MarkdownInline]) -> [String] {
            if let cached = cachedImageURLs, cached.inlines == inlines {
                return cached.urls
            }

            let urls = PullRequestMarkdownInline.imageURLs(in: inlines)
            cachedImageURLs = (inlines, urls)
            return urls
        }

        /// 根据配置和当前需求集合内已就绪图片生成比对签名，隔离历史无关图片键。
        func makeSignature(for configuration: Configuration, activeURLs: Set<String>) -> Signature {
            Signature(
                inlines: configuration.inlines,
                fontName: configuration.baseFont.fontName,
                fontSize: configuration.baseFont.pointSize,
                color: configuration.baseColor,
                alignment: configuration.alignment,
                loadedURLs: Set(images.keys).intersection(activeURLs)
            )
        }

        /// 裁剪旧图片并同步全局缓存，按签名复用或重建富文本，不改动 `NSTextStorage` 写入签名。
        func resolvedString(
            for configuration: Configuration,
            imageURLs: [String]
        ) -> (signature: Signature, string: NSAttributedString) {
            let activeURLs = Set(imageURLs)

            // 移除不再属于当前节点的历史图片，避免跨复用滞留内存并污染签名
            if !images.isEmpty {
                images = images.filter { activeURLs.contains($0.key) }
            }

            let loader = PullRequestMarkdownImageLoader.shared

            for url in imageURLs where images[url] == nil {
                if let cached = loader.cachedImage(for: url) {
                    images[url] = cached
                }
            }

            let targetSignature = makeSignature(for: configuration, activeURLs: activeURLs)

            if let cached = cachedAttributedString, cached.signature == targetSignature {
                return cached
            }

            let attributed = PullRequestMarkdownInline.attributedString(
                from: configuration.inlines,
                baseFont: configuration.baseFont,
                baseColor: configuration.baseColor,
                alignment: configuration.alignment,
                inlineImages: images
            )

            cachedAttributedString = (targetSignature, attributed)

            if lastMeasured?.signature != targetSignature {
                lastMeasured = nil
            }

            if lastNaturalMeasured?.signature != targetSignature {
                lastNaturalMeasured = nil
            }

            return (targetSignature, attributed)
        }

        /// 单张行内图片就绪后立即渐进写入视图并通知外层重算高度，防止后续任务取消丢失通知。
        func applyLoadedImage(_ image: NSImage, for url: String, in view: NSTextView) {
            let activeURLs = Set(imageURLs(for: currentConfiguration.inlines))

            // 若在异步等待期间视图内容已切换且不再需要该图片，则放弃回填
            guard activeURLs.contains(url) else {
                return
            }

            images = images.filter { activeURLs.contains($0.key) }
            images[url] = image
            requestedURLs.remove(url)

            let updatedSignature = makeSignature(for: currentConfiguration, activeURLs: activeURLs)

            let attributed = PullRequestMarkdownInline.attributedString(
                from: currentConfiguration.inlines,
                baseFont: currentConfiguration.baseFont,
                baseColor: currentConfiguration.baseColor,
                alignment: currentConfiguration.alignment,
                inlineImages: images
            )

            signature = updatedSignature
            cachedAttributedString = (updatedSignature, attributed)
            lastMeasured = nil
            lastNaturalMeasured = nil

            view.textStorage?.setAttributedString(attributed)
            view.invalidateIntrinsicContentSize()
            onHeightChange?()
        }

        /// 点击链接时只允许安全外链交给系统打开，其余协议或锚点静默拦截。
        func textView(_: NSTextView, clickedOnLink link: Any, at _: Int) -> Bool {
            let url: URL? =
                if let direct = link as? URL {
                    direct
                } else if let raw = link as? String {
                    URL(string: raw)
                } else {
                    nil
                }

            guard
                let url,
                let scheme = url.scheme?.lowercased(),
                ["http", "https", "mailto"].contains(scheme)
            else { return true }

            NSWorkspace.shared.open(url)
            return true
        }
    }
}

// MARK: - Private

extension PullRequestMarkdownRichText {
    /// 当前渲染所需的完整输入参数快照。
    private var currentConfiguration: Coordinator.Configuration {
        Coordinator.Configuration(
            inlines: inlines,
            baseFont: baseFont,
            baseColor: baseColor,
            alignment: alignment
        )
    }

    /// 启动尚未缓存的行内图片异步下载，每张就绪后立即渐进提交并通知外层重算行高。
    private func scheduleMissingInlineImages(
        urls: [String],
        in view: NSTextView,
        coordinator: Coordinator
    ) {
        var seen: Set<String> = []
        let missing = urls.filter { coordinator.images[$0] == nil && seen.insert($0).inserted }

        guard !missing.isEmpty else {
            coordinator.imageTask?.cancel()
            coordinator.imageTask = nil
            coordinator.requestedURLs = []
            return
        }

        let missingSet = Set(missing)

        guard coordinator.requestedURLs != missingSet else {
            return
        }

        coordinator.requestedURLs = missingSet
        coordinator.imageTask?.cancel()

        let client = imageClient

        coordinator.imageTask = Task { @MainActor [weak view, weak coordinator] in
            let loader = PullRequestMarkdownImageLoader.shared

            for url in missing {
                guard !Task.isCancelled else { return }

                if let image = await loader.loadImage(from: url, client: client) {
                    guard !Task.isCancelled, let view, let coordinator else { return }

                    coordinator.applyLoadedImage(image, for: url, in: view)
                }
            }
        }
    }

    /// 复用或重新测算在给定最大宽度约束下的自然宽高。
    private func measuredNaturalSize(
        for resolved: (signature: Coordinator.Signature, string: NSAttributedString),
        maxWidth: CGFloat,
        coordinator: Coordinator
    ) -> CGSize {
        if
            let cached = coordinator.lastNaturalMeasured,
            cached.signature == resolved.signature,
            cached.maxWidth == maxWidth
        {
            return CGSize(width: max(1, cached.size.width), height: max(1, cached.size.height))
        }

        let natural = naturalSize(of: resolved.string, maxWidth: maxWidth)
        coordinator.lastNaturalMeasured = (resolved.signature, maxWidth, natural)
        return CGSize(width: max(1, natural.width), height: max(1, natural.height))
    }

    /// 在给定最大宽度下测算未指定提议宽度时的自然宽高。
    private func naturalSize(of string: NSAttributedString, maxWidth: CGFloat) -> CGSize {
        let storage = NSTextStorage(attributedString: string)
        let layoutManager = NSLayoutManager()
        let container = NSTextContainer(size: NSSize(width: maxWidth, height: .greatestFiniteMagnitude))
        container.lineFragmentPadding = 0

        layoutManager.addTextContainer(container)
        storage.addLayoutManager(layoutManager)
        layoutManager.ensureLayout(for: container)

        let used = layoutManager.usedRect(for: container)
        return CGSize(width: ceil(used.width), height: ceil(used.height))
    }
}
