import AppKit
import SpookyDomain

// MARK: - PullRequestMarkdownInline

/// 将 `MarkdownInline` 行内抽象语法树转换为富文本与纯文本，覆盖全部 16 种行内元素。
enum PullRequestMarkdownInline {
    /// 把行内节点数组转换为可排版、可点击与支持颜色芯片/行内图片的富文本。
    static func attributedString(
        from inlines: [MarkdownInline],
        baseFont: NSFont,
        baseColor: NSColor,
        alignment: NSTextAlignment = .natural,
        paragraphSpacing: CGFloat = 0,
        inlineImages: [String: NSImage] = [:]
    ) -> NSMutableAttributedString {
        let output = NSMutableAttributedString()
        let state = InlineState(font: baseFont, color: baseColor)

        append(inlines, state: state, inlineImages: inlineImages, to: output)

        guard output.length > 0 else {
            return output
        }

        applyParagraphStyle(
            to: output,
            alignment: alignment,
            paragraphSpacing: paragraphSpacing
        )

        return output
    }

    /// 递归提取行内节点列表中的可读纯文本。
    static func plainText(from inlines: [MarkdownInline]) -> String {
        var result = ""

        for inline in inlines {
            switch inline {
            case .text(let value), .keyboard(let value):
                result += value

            case .softBreak, .hardBreak:
                result += "\n"

            case .code(let value, _):
                result += value

            case .math(_, let rendered):
                result += rendered

            case .emphasis(let children),
                 .strong(let children),
                 .strikethrough(let children),
                 .underline(let children),
                 .highlight(let children),
                 .superscript(let children),
                 .subscript(let children):
                result += plainText(from: children)

            case .link(let url, _, let content):
                let inner = plainText(from: content)
                result += inner.isEmpty ? url : inner

            case .image(let url, let alt, _, _, _):
                result += alt.isEmpty ? url : alt

            case .footnoteReference(_, let number):
                result += "[\(number)]"
            }
        }

        return result
    }

    /// 收集行内节点中的全部图片 URL，供富文本视图异步预加载。
    static func imageURLs(in inlines: [MarkdownInline]) -> [String] {
        var urls: [String] = []

        for inline in inlines {
            switch inline {
            case .image(let url, _, _, _, _):
                urls.append(url)

            case .emphasis(let children),
                 .strong(let children),
                 .strikethrough(let children),
                 .underline(let children),
                 .highlight(let children),
                 .superscript(let children),
                 .subscript(let children),
                 .link(_, _, let children):
                urls.append(contentsOf: imageURLs(in: children))

            case .text, .softBreak, .hardBreak, .code, .keyboard, .math, .footnoteReference:
                break
            }
        }

        return urls
    }
}

// MARK: - PullRequestMarkdownInline + Rendering

extension PullRequestMarkdownInline {
    /// 递归渲染行内样式时向下传递的排版状态。
    private struct InlineState {
        /// 当前字形。
        var font: NSFont

        /// 当前文字颜色。
        var color: NSColor

        /// 删除线开关。
        var strikethrough = false

        /// 下划线开关。
        var underline = false

        /// 背景高亮色。
        var highlightColor: NSColor? = nil

        /// 基线偏移（正值上标，负值下标）。
        var baselineOffset: CGFloat = 0

        /// 外层链接地址。
        var linkURL: URL? = nil

        /// 外层悬停提示文本。
        var toolTip: String? = nil

        /// 构造对应当前状态的富文本属性字典。
        func attributes() -> [NSAttributedString.Key: Any] {
            var result: [NSAttributedString.Key: Any] = [
                .font: font,
                .foregroundColor: color,
            ]

            if strikethrough {
                result[.strikethroughStyle] = NSUnderlineStyle.single.rawValue
            }

            if underline {
                result[.underlineStyle] = NSUnderlineStyle.single.rawValue
            }

            if let highlightColor {
                result[.backgroundColor] = highlightColor
            }

            if baselineOffset != 0 {
                result[.baselineOffset] = baselineOffset
            }

            if let linkURL {
                result[.link] = linkURL
            }

            if let toolTip, !toolTip.isEmpty {
                result[.toolTip] = toolTip
            }

            return result
        }
    }

    /// 递归追加一组行内节点到目标富文本缓冲。
    private static func append(
        _ inlines: [MarkdownInline],
        state: InlineState,
        inlineImages: [String: NSImage],
        to output: NSMutableAttributedString
    ) {
        for inline in inlines {
            appendSingle(inline, state: state, inlineImages: inlineImages, to: output)
        }
    }

    /// 渲染单个行内节点；容器类样式叠加到状态后向下递归。
    private static func appendSingle(
        _ inline: MarkdownInline,
        state: InlineState,
        inlineImages: [String: NSImage],
        to output: NSMutableAttributedString
    ) {
        switch inline {
        case .text(let value):
            output.append(NSAttributedString(string: value, attributes: state.attributes()))

        case .softBreak, .hardBreak:
            output.append(NSAttributedString(string: "\n", attributes: state.attributes()))

        case .code(let value, let colorHex):
            appendCode(value, colorHex: colorHex, state: state, to: output)

        case .emphasis(let children):
            var next = state
            next.font = PullRequestMarkdown.Style.adding(.italic, to: state.font)
            append(children, state: next, inlineImages: inlineImages, to: output)

        case .strong(let children):
            var next = state
            next.font = PullRequestMarkdown.Style.adding(.bold, to: state.font)
            append(children, state: next, inlineImages: inlineImages, to: output)

        case .strikethrough(let children):
            var next = state
            next.strikethrough = true
            append(children, state: next, inlineImages: inlineImages, to: output)

        case .underline(let children):
            var next = state
            next.underline = true
            append(children, state: next, inlineImages: inlineImages, to: output)

        case .highlight(let children):
            var next = state
            next.highlightColor = AppPalette.nsColor("text_view_warning_background_color")
            append(children, state: next, inlineImages: inlineImages, to: output)

        case .superscript(let children):
            let next = scaledScriptState(from: state, superscript: true)
            append(children, state: next, inlineImages: inlineImages, to: output)

        case .subscript(let children):
            let next = scaledScriptState(from: state, superscript: false)
            append(children, state: next, inlineImages: inlineImages, to: output)

        case .keyboard(let value):
            appendKeyboard(value, state: state, to: output)

        case .math(_, let rendered):
            var next = state
            next.font = PullRequestMarkdown.Style.serifItalic(size: state.font.pointSize)
            output.append(NSAttributedString(string: rendered, attributes: next.attributes()))

        case .link(let url, let title, let content):
            appendLink(url: url, title: title, content: content, state: state, inlineImages: inlineImages, to: output)

        case .image(let url, let alt, let title, let width, let height):
            appendImage(
                ImageDescriptor(url: url, alt: alt, title: title, width: width, height: height),
                state: state,
                inlineImages: inlineImages,
                to: output
            )

        case .footnoteReference(_, let number):
            var next = scaledScriptState(from: state, superscript: true)

            if next.linkURL == nil {
                next.color = .secondaryLabelColor
            }

            output.append(NSAttributedString(string: "[\(number)]", attributes: next.attributes()))
        }
    }

    /// 渲染行内代码，并在识别出十六进制色值时于后方附加 10 × 10 圆角色块。
    private static func appendCode(
        _ value: String,
        colorHex: String?,
        state: InlineState,
        to output: NSMutableAttributedString
    ) {
        let size = max(10, state.font.pointSize - 1)
        var codeState = state
        codeState.font = NSFont.userFixedPitchFont(ofSize: size)
            ?? .monospacedSystemFont(ofSize: size, weight: .regular)
        codeState.highlightColor = AppPalette.nsColor("repository_pullrequests_code_block_background_color")
        output.append(NSAttributedString(string: value, attributes: codeState.attributes()))

        guard let colorHex, let chipColor = nsColor(hex: colorHex) else {
            return
        }

        // 在代码与色块之间留出窄间距，色块使用基础属性避免继承代码底色
        output.append(NSAttributedString(string: "\u{2009}", attributes: state.attributes()))

        let attachment = NSTextAttachment()
        attachment.image = colorChipImage(color: chipColor)
        attachment.bounds = NSRect(x: 0, y: -1.5, width: 10, height: 10)

        let chipString = NSMutableAttributedString(attachment: attachment)
        chipString.addAttributes(state.attributes(), range: NSRange(location: 0, length: chipString.length))
        output.append(chipString)
    }

    /// 渲染 `<kbd>` 键盘按键样式：等宽微缩字体配淡底色与前后窄空白。
    private static func appendKeyboard(
        _ value: String,
        state: InlineState,
        to output: NSMutableAttributedString
    ) {
        let size = max(10, state.font.pointSize * 0.88)
        var kbdState = state
        kbdState.font = NSFont.userFixedPitchFont(ofSize: size)
            ?? .monospacedSystemFont(ofSize: size, weight: .medium)
        kbdState.highlightColor = AppPalette.nsColor("repository_pullrequests_code_block_background_color")
        output.append(NSAttributedString(string: "\u{2009}\(value)\u{2009}", attributes: kbdState.attributes()))
    }
}

// MARK: - PullRequestMarkdownInline + Helpers

extension PullRequestMarkdownInline {
    /// 打包行内图片渲染所需的资源属性。
    private struct ImageDescriptor {
        /// 图片资源地址。
        let url: String

        /// 替代说明文字。
        let alt: String

        /// 可选悬停提示文本。
        let title: String?

        /// 可选宽度限制。
        let width: Int?

        /// 可选高度限制。
        let height: Int?
    }

    /// 渲染超链接；内容为空时展示链接本身。
    private static func appendLink(
        url: String,
        title: String?,
        content: [MarkdownInline],
        state: InlineState,
        inlineImages: [String: NSImage],
        to output: NSMutableAttributedString
    ) {
        var next = state

        if let parsed = safeLinkURL(from: url) {
            next.linkURL = parsed
            next.color = .linkColor
        }

        if let title, !title.isEmpty {
            next.toolTip = title
        }

        let children = content.isEmpty ? [.text(url)] : content
        append(children, state: next, inlineImages: inlineImages, to: output)
    }

    /// 渲染行内图片：已加载时嵌入附件图片，否则展示可选中、可点击的文字占位。
    private static func appendImage(
        _ descriptor: ImageDescriptor,
        state: InlineState,
        inlineImages: [String: NSImage],
        to output: NSMutableAttributedString
    ) {
        if let image = inlineImages[descriptor.url] {
            let size = fittedInlineImageSize(
                for: image,
                width: descriptor.width,
                height: descriptor.height
            )
            let attachment = NSTextAttachment()
            attachment.image = image
            attachment.bounds = NSRect(origin: CGPoint(x: 0, y: -3), size: size)

            let imageString = NSMutableAttributedString(attachment: attachment)
            var attributes = state.attributes()

            if let tip = descriptor.title ?? (descriptor.alt.isEmpty ? nil : descriptor.alt) {
                attributes[.toolTip] = tip
            }

            imageString.addAttributes(attributes, range: NSRange(location: 0, length: imageString.length))
            output.append(imageString)
            return
        }

        var next = state

        if next.linkURL == nil, let parsed = safeLinkURL(from: descriptor.url) {
            next.linkURL = parsed
            next.color = .linkColor
        }

        if let title = descriptor.title, !title.isEmpty {
            next.toolTip = title
        }

        let label = descriptor.alt.isEmpty ? descriptor.url : descriptor.alt
        output.append(NSAttributedString(string: label, attributes: next.attributes()))
    }

    /// 计算上标或下标的缩小字号与基线偏移状态。
    private static func scaledScriptState(from state: InlineState, superscript: Bool) -> InlineState {
        let baseSize = state.font.pointSize
        let scaledSize = max(9, (baseSize * 0.75).rounded())
        var next = state
        next.font = NSFont(descriptor: state.font.fontDescriptor, size: scaledSize) ?? state.font
        next.baselineOffset += superscript ? baseSize * 0.3 : -baseSize * 0.18
        return next
    }

    /// 把对齐与末行段后间距写入富文本，软/硬换行断开的前置行段后间距保持为 0。
    private static func applyParagraphStyle(
        to output: NSMutableAttributedString,
        alignment: NSTextAlignment,
        paragraphSpacing: CGFloat
    ) {
        let finalStyle = NSMutableParagraphStyle()
        finalStyle.alignment = alignment
        finalStyle.paragraphSpacing = paragraphSpacing

        let lineStyle = NSMutableParagraphStyle()
        lineStyle.alignment = alignment
        lineStyle.paragraphSpacing = 0

        let fullRange = NSRange(location: 0, length: output.length)
        output.addAttribute(.paragraphStyle, value: finalStyle, range: fullRange)

        guard paragraphSpacing > 0 else {
            return
        }

        let newline = UInt16(UInt8(ascii: "\n"))
        var start = 0

        for (offset, unit) in output.string.utf16.enumerated() where unit == newline {
            guard offset < output.length - 1 else {
                break
            }

            output.addAttribute(
                .paragraphStyle,
                value: lineStyle,
                range: NSRange(location: start, length: offset + 1 - start)
            )

            start = offset + 1
        }
    }

    /// 绘制 10 × 10 圆角颜色芯片图像，并加 1 pt 细描边以兼顾极浅与极深色值。
    private static func colorChipImage(color: NSColor) -> NSImage {
        let size = NSSize(width: 10, height: 10)

        return NSImage(size: size, flipped: false) { rect in
            let inset = rect.insetBy(dx: 0.5, dy: 0.5)
            let path = NSBezierPath(roundedRect: inset, xRadius: 2.5, yRadius: 2.5)
            color.setFill()
            path.fill()
            NSColor.labelColor.withAlphaComponent(0.22).setStroke()
            path.lineWidth = 1
            path.stroke()
            return true
        }
    }

    /// 将 `#RGB`、`#RGBA`、`#RRGGBB` 或 `#RRGGBBAA` 解析为 `NSColor`。
    private static func nsColor(hex: String) -> NSColor? {
        let raw = hex.hasPrefix("#") ? String(hex.dropFirst()) : hex
        let chars = Array(raw)

        guard [3, 4, 6, 8].contains(chars.count), chars.allSatisfy(\.isHexDigit) else {
            return nil
        }

        let normalized: String =
            if chars.count <= 4 {
                chars.map { "\($0)\($0)" }.joined()
            } else {
                raw
            }

        guard let value = UInt64(normalized, radix: 16) else {
            return nil
        }

        let hasAlpha = normalized.count == 8
        let shift = hasAlpha ? 8 : 0
        let r = CGFloat((value >> (16 + shift)) & 0xFF) / 255
        let g = CGFloat((value >> (8 + shift)) & 0xFF) / 255
        let b = CGFloat((value >> shift) & 0xFF) / 255
        let a = hasAlpha ? CGFloat(value & 0xFF) / 255 : 1

        return NSColor(srgbRed: r, green: g, blue: b, alpha: a)
    }

    /// 按可选宽高与最大限制缩放行内图片尺寸。
    private static func fittedInlineImageSize(for image: NSImage, width: Int?, height: Int?) -> NSSize {
        let natural = image.size.width > 0 && image.size.height > 0
            ? image.size
            : NSSize(width: 20, height: 20)

        let aspect = natural.width / max(natural.height, 1)
        var target: NSSize =
            switch (width, height) {
            case (.some(let w), .some(let h)) where w > 0 && h > 0:
                NSSize(width: CGFloat(w), height: CGFloat(h))

            case (.some(let w), _) where w > 0:
                NSSize(width: CGFloat(w), height: CGFloat(w) / aspect)

            case (_, .some(let h)) where h > 0:
                NSSize(width: CGFloat(h) * aspect, height: CGFloat(h))

            default:
                natural
            }

        let maxWidth: CGFloat = 480
        let maxHeight: CGFloat = 300

        if target.width > maxWidth {
            let scale = maxWidth / target.width
            target = NSSize(width: maxWidth, height: target.height * scale)
        }

        if target.height > maxHeight {
            let scale = maxHeight / target.height
            target = NSSize(width: target.width * scale, height: maxHeight)
        }

        return target
    }

    /// 仅接受安全的跳转协议，避免无效或危险 URI 传入 AppKit 链接属性。
    private static func safeLinkURL(from raw: String) -> URL? {
        guard
            let url = URL(string: raw),
            let scheme = url.scheme?.lowercased(),
            ["http", "https", "mailto"].contains(scheme)
        else { return nil }

        return url
    }
}
