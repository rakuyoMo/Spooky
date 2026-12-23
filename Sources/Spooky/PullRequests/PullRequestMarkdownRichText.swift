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
        coordinator.currentConfiguration = Coordinator.Configuration(
            inlines: inlines,
            baseFont: baseFont,
            baseColor: baseColor,
            alignment: alignment
        )

        let urls = PullRequestMarkdownInline.imageURLs(in: inlines)
        let loader = PullRequestMarkdownImageLoader.shared

        for url in urls where coordinator.images[url] == nil {
            if let cached = loader.cachedImage(for: url) {
                coordinator.images[url] = cached
            }
        }

        let signature = coordinator.makeSignature(for: coordinator.currentConfiguration)

        if coordinator.signature != signature {
            coordinator.signature = signature
            view.textStorage?.setAttributedString(renderedString(images: coordinator.images))
        }

        scheduleMissingInlineImages(urls: urls, in: view, coordinator: coordinator)
    }

    /// 按给出宽度或表格单元格受限自然宽度测算精准尺寸。
    func sizeThatFits(_ proposal: ProposedViewSize, nsView _: NSTextView, context: Context) -> CGSize? {
        let string = renderedString(images: context.coordinator.images)

        if let width = proposal.width, width.isFinite, width > 0 {
            let height = PullRequestMarkdown.height(of: string, width: width)
            return CGSize(width: width, height: max(1, height))
        }

        let natural = naturalSize(of: string, maxWidth: 360)
        return CGSize(width: max(1, natural.width), height: max(1, natural.height))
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

        /// 根据配置和当前已就绪图片生成比对签名。
        func makeSignature(for configuration: Configuration) -> Signature {
            Signature(
                inlines: configuration.inlines,
                fontName: configuration.baseFont.fontName,
                fontSize: configuration.baseFont.pointSize,
                color: configuration.baseColor,
                alignment: configuration.alignment,
                loadedURLs: Set(images.keys)
            )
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
    /// 启动尚未缓存的行内图片异步下载，完成后就地替换并通知外层重算行高。
    private func scheduleMissingInlineImages(
        urls: [String],
        in view: NSTextView,
        coordinator: Coordinator
    ) {
        let missing = urls.filter { coordinator.images[$0] == nil }

        guard !missing.isEmpty else {
            coordinator.imageTask?.cancel()
            coordinator.imageTask = nil
            coordinator.requestedURLs = []
            return
        }

        guard coordinator.requestedURLs != Set(missing) else {
            return
        }

        coordinator.requestedURLs = Set(missing)
        coordinator.imageTask?.cancel()

        let client = imageClient

        coordinator.imageTask = Task { @MainActor [weak view, weak coordinator] in
            var updated = false
            let loader = PullRequestMarkdownImageLoader.shared

            for url in missing {
                guard !Task.isCancelled else { return }

                if let image = await loader.loadImage(from: url, client: client) {
                    coordinator?.images[url] = image
                    updated = true
                }
            }

            guard !Task.isCancelled, updated, let view, let coordinator else {
                return
            }

            let config = coordinator.currentConfiguration
            coordinator.signature = coordinator.makeSignature(for: config)

            let attributed = PullRequestMarkdownInline.attributedString(
                from: config.inlines,
                baseFont: config.baseFont,
                baseColor: config.baseColor,
                alignment: config.alignment,
                inlineImages: coordinator.images
            )

            view.textStorage?.setAttributedString(attributed)
            view.invalidateIntrinsicContentSize()
            coordinator.onHeightChange?()
        }
    }

    /// 合并已缓存与协调器持有图片，生成当前富文本。
    private func renderedString(images: [String: NSImage]) -> NSAttributedString {
        PullRequestMarkdownInline.attributedString(
            from: inlines,
            baseFont: baseFont,
            baseColor: baseColor,
            alignment: alignment,
            inlineImages: images
        )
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
