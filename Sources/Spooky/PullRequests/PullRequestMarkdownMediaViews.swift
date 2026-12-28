import AppKit
import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - PullRequestMarkdownTableView

/// 原生 GFM 与 HTML 表格视图：支持列对齐、粗体表头、交替行底色、1 pt 边框与超宽横向滚动。
struct PullRequestMarkdownTableView: View {
    /// 各列对齐方式。
    let alignments: [MarkdownAlignment]

    /// 表头单元格行内节点列表。
    let headers: [[MarkdownInline]]

    /// 数据行各单元格行内节点列表。
    let rows: [[[MarkdownInline]]]

    /// 是否位于引用块内部。
    var isQuoted = false

    /// 托管客户端，供单元格内行内图片加载参考。
    var imageClient: HostingClient? = nil

    /// 单元格内图片就绪时的高度刷新回调。
    var onHeightChange: (() -> Void)? = nil

    /// 横向可滚动的网格表格。
    var body: some View {
        let columns = max(1, alignments.count, headers.count, rows.map(\.count).max() ?? 0)
        let totalRows = (headers.isEmpty ? 0 : 1) + rows.count

        ScrollView(.horizontal) {
            tableGrid(columns: columns, totalRows: totalRows)
                .fixedSize()
                .clipShape(RoundedRectangle(cornerRadius: 6))
                .overlay {
                    RoundedRectangle(cornerRadius: 6)
                        .strokeBorder(AppPalette.color("general_border_color"), lineWidth: 1)
                }
        }
    }
}

// MARK: - PullRequestMarkdownTableView + Helpers

extension PullRequestMarkdownTableView {
    /// 映射 AST 对齐方式到 AppKit 文本对齐。
    private static func nsAlignment(_ alignment: MarkdownAlignment) -> NSTextAlignment {
        switch alignment {
        case .left: .left
        case .center: .center
        case .right: .right
        case .unspecified: .left
        }
    }

    /// 映射 AST 对齐方式到 SwiftUI 单元格对齐。
    private static func swiftUIAlignment(_ alignment: MarkdownAlignment) -> Alignment {
        switch alignment {
        case .left: .leading
        case .center: .center
        case .right: .trailing
        case .unspecified: .leading
        }
    }

    /// 组装表头与数据行组成的网格视图。
    private func tableGrid(columns: Int, totalRows: Int) -> some View {
        Grid(alignment: .leading, horizontalSpacing: 0, verticalSpacing: 0) {
            if !headers.isEmpty {
                headerRow(columns: columns, totalRows: totalRows)
            }

            ForEach(rows.indices, id: \.self) { rowIndex in
                dataRow(rowIndex: rowIndex, columns: columns, totalRows: totalRows)
            }
        }
    }

    /// 渲染表头行。
    private func headerRow(columns: Int, totalRows: Int) -> some View {
        GridRow {
            ForEach(0 ..< columns, id: \.self) { column in
                cellView(
                    inlines: column < headers.count ? headers[column] : [],
                    column: column,
                    hasTrailingBorder: column < columns - 1,
                    hasBottomBorder: totalRows > 1,
                    isHeader: true,
                    background: AppPalette.color("repository_pullrequests_code_block_background_color")
                )
            }
        }
    }

    /// 渲染单条数据行。
    private func dataRow(rowIndex: Int, columns: Int, totalRows: Int) -> some View {
        let gridRow = (headers.isEmpty ? 0 : 1) + rowIndex
        let background: Color = rowIndex.isMultiple(of: 2)
            ? .clear
            : AppPalette.color("general_alternate_row_background_color")

        return GridRow {
            ForEach(0 ..< columns, id: \.self) { column in
                let rowCells = rows[rowIndex]
                cellView(
                    inlines: column < rowCells.count ? rowCells[column] : [],
                    column: column,
                    hasTrailingBorder: column < columns - 1,
                    hasBottomBorder: gridRow < totalRows - 1,
                    isHeader: false,
                    background: background
                )
            }
        }
    }

    /// 渲染单个表格单元格并按行列位置绘制内部 1 pt 分隔线。
    private func cellView(
        inlines: [MarkdownInline],
        column: Int,
        hasTrailingBorder: Bool,
        hasBottomBorder: Bool,
        isHeader: Bool,
        background: Color
    ) -> some View {
        let align = column < alignments.count ? alignments[column] : .unspecified
        let font = isHeader ? NSFont.systemFont(ofSize: 13, weight: .bold) : PullRequestMarkdown.Style.body
        let color: NSColor = isQuoted ? .secondaryLabelColor : .labelColor

        return Group {
            if inlines.isEmpty {
                Color.clear
                    .frame(minWidth: 24, minHeight: 18)
            } else {
                PullRequestMarkdownRichText(
                    inlines: inlines,
                    baseFont: font,
                    baseColor: color,
                    alignment: Self.nsAlignment(align),
                    imageClient: imageClient,
                    idealMaxWidth: 360,
                    onHeightChange: onHeightChange
                )
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: Self.swiftUIAlignment(align))
        .background(background)
        .overlay(alignment: .trailing) {
            if hasTrailingBorder {
                Rectangle()
                    .fill(AppPalette.color("general_border_color"))
                    .frame(width: 1)
            }
        }
        .overlay(alignment: .bottom) {
            if hasBottomBorder {
                Rectangle()
                    .fill(AppPalette.color("general_border_color"))
                    .frame(height: 1)
            }
        }
    }
}

// MARK: - PullRequestMarkdownImageView

/// 块级图片视图：异步从纯内存缓存加载图片，尊重可选宽高与外链跳转，并在加载完成后触发高度重算。
struct PullRequestMarkdownImageView: View {
    /// 图片资源地址。
    let url: String

    /// 图片替代说明文字。
    let alt: String

    /// 悬停提示文本。
    let title: String?

    /// 可选 HTML 宽度属性。
    let width: Int?

    /// 可选 HTML 高度属性。
    let height: Int?

    /// 外层包覆链接地址（如 Badge 徽章外链）。
    let linkURL: String?

    /// 块级图片对齐方式。
    let align: MarkdownAlignment?

    /// 托管服务客户端，供同主机私有图片参考。
    var imageClient: HostingClient? = nil

    /// 图片加载完成后的行高重算回调。
    var onHeightChange: (() -> Void)? = nil

    /// 异步加载得到的图像。
    @State
    private var loadedImage: NSImage? = nil

    /// 是否已完成本次地址加载尝试。
    @State
    private var didFinishLoad = false

    /// 展示已缓存或异步加载的图片；加载中显示小转圈，失败时展示带图标的替代文案与可点击链接。
    var body: some View {
        let resolvedImage = loadedImage ?? PullRequestMarkdownImageLoader.shared.cachedImage(for: url)

        content(for: resolvedImage)
            .frame(maxWidth: .infinity, alignment: frameAlignment)
            .task(id: url) {
                didFinishLoad = false
                loadedImage = PullRequestMarkdownImageLoader.shared.cachedImage(for: url)

                if loadedImage == nil {
                    let fetched = await PullRequestMarkdownImageLoader.shared.loadImage(from: url, client: imageClient)

                    guard !Task.isCancelled else { return }

                    loadedImage = fetched
                    didFinishLoad = true

                    if fetched != nil {
                        onHeightChange?()
                    }
                } else {
                    didFinishLoad = true
                }
            }
    }
}

// MARK: - PullRequestMarkdownImageView + Private

extension PullRequestMarkdownImageView {
    /// 加载中占位指示器。
    private var loadingView: some View {
        HStack(spacing: 6) {
            ProgressView()
                .controlSize(.small)

            if !alt.isEmpty {
                Text(alt)
                    .font(.system(size: 12))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
            }
        }
        .padding(.vertical, 4)
    }

    /// 加载失败时的优雅占位卡片：带图标的 `alt` 文字与可点击外链。
    private var fallbackView: some View {
        let labelText = alt.isEmpty ? url : alt
        let target = openableURL(from: linkURL) ?? openableURL(from: url)

        return HStack(spacing: 6) {
            Image(systemName: "photo")
                .foregroundStyle(.secondary)

            if let target {
                Button {
                    NSWorkspace.shared.open(target)
                } label: {
                    Text(labelText)
                        .foregroundStyle(Color.accentColor)
                        .underline()
                        .lineLimit(2)
                }
                .buttonStyle(.plain)
                .help(title ?? target.absoluteString)
            } else {
                Text(labelText)
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
            }
        }
        .font(.system(size: 12))
        .padding(.horizontal, 8)
        .padding(.vertical, 6)
        .background(AppPalette.color("general_alternate_row_background_color"))
        .clipShape(RoundedRectangle(cornerRadius: 6))
        .overlay {
            RoundedRectangle(cornerRadius: 6)
                .strokeBorder(AppPalette.color("general_border_color"), lineWidth: 1)
        }
    }

    /// 块级对齐方式映射到 SwiftUI 容器对齐。
    private var frameAlignment: Alignment {
        switch align {
        case .center: .center
        case .right: .trailing
        case .left, .unspecified, nil: .leading
        }
    }

    /// 根据是否已解码图片切换主体展示内容并包覆可选外链按钮。
    @ViewBuilder
    private func content(for image: NSImage?) -> some View {
        if let image {
            let rendered = renderedImage(image)

            if let target = openableURL(from: linkURL) {
                Button {
                    NSWorkspace.shared.open(target)
                } label: {
                    rendered
                }
                .buttonStyle(.plain)
                .help(title ?? target.absoluteString)
            } else {
                rendered
                    .help(title ?? alt)
            }
        } else if didFinishLoad {
            fallbackView
        } else {
            loadingView
        }
    }

    /// 渲染已加载图片，限制最大显示尺寸不撑破容器并保持纵横比。
    private func renderedImage(_ image: NSImage) -> some View {
        let naturalWidth = image.size.width > 0 ? image.size.width : nil
        let targetWidth = width.flatMap { $0 > 0 ? CGFloat($0) : nil }
        let targetHeight = height.flatMap { $0 > 0 ? CGFloat($0) : nil }

        return Image(nsImage: image)
            .resizable()
            .aspectRatio(contentMode: .fit)
            .frame(
                maxWidth: targetWidth ?? naturalWidth,
                maxHeight: targetHeight
            )
            .clipShape(RoundedRectangle(cornerRadius: 4))
    }

    /// 校验可点击外链，仅接受 `http://` 与 `https://`。
    private func openableURL(from raw: String?) -> URL? {
        guard
            let raw,
            let parsed = URL(string: raw),
            let scheme = parsed.scheme?.lowercased(),
            scheme == "http" || scheme == "https"
        else { return nil }

        return parsed
    }
}
