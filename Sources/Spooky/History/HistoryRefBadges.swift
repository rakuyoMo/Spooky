import SpookyMacAdapters
import SwiftUI

// MARK: - HistoryRefBadges

/// 提交行里的引用标记：HEAD 指向这个提交时最前面是一个蓝色的 HEAD，其后是指向它的各个引用，排成一行，默认最宽 300 pt。
///
/// 从开头起放得下的标记照常显示，从第一个放不下的起折叠成一个 “…”；只占排出来的宽度，不在行里留空。
struct HistoryRefBadges: View {
    /// 提交行里一行标记的默认最大宽度。
    static let defaultMaxWidth: CGFloat = 300

    /// 指向这个提交的完整引用。
    let references: [RepositoryReference]

    /// HEAD 是否指向这个提交。
    let isHead: Bool

    /// 选中行里的标记一律用选中配色。
    let selected: Bool

    /// 窗口的签名校验入口。
    let signatures: CommitSignatureStore

    /// 一行标记的最大宽度：提交行 300 pt；详情头部的 Refs 行不设上限，按可用宽度排。
    var maxWidth = Self.defaultMaxWidth

    /// 线性量出每个标记，只放得下的前缀与省略号。
    var body: some View {
        let hintedTag = references.first {
            !$0.isLocal && !$0.isRemote && !$0.isStash
        }?.id

        RefBadgeLayout(limit: maxWidth) {
            if isHead {
                measurementBadge { badge("HEAD", color: "blue") }
            }

            ForEach(references) { reference in
                measurementBadge { badge(reference, hintedTag: hintedTag) }
            }

            measurementBadge { badge("…", color: "gray") }
        }
    }

    /// 零尺寸测量项切换为空白且不进入辅助功能，正常尺寸仍保留原徽标。
    private func measurementBadge<Content: View>(
        @ViewBuilder content: () -> Content
    ) -> some View {
        ViewThatFits(in: .horizontal) {
            content()
                .fixedSize()

            Color.clear
                .frame(width: 0, height: 0)
                .accessibilityHidden(true)
        }
    }

    /// 一个引用标记：本地分支蓝、远端分支灰、储藏红、标签黄；只有标签标记可点。
    ///
    /// - Parameters:
    ///   - reference: 要显示的引用。
    ///   - hintedTag: 第一枚标签的完整引用名。
    @ViewBuilder
    private func badge(_ reference: RepositoryReference, hintedTag: String?) -> some View {
        if reference.isLocal || reference.isRemote {
            badge(reference.name, color: reference.isLocal ? "blue" : "gray")
        } else if reference.isStash {
            badge("stash", color: "red")
        } else {
            TagBadgeButton(reference: reference.id, signatures: signatures, showsHint: reference.id == hintedTag) {
                badge(reference.name, color: "yellow")
            }
        }
    }

    /// 一个标记：11 pt 文字，左右留 4 pt、上下留 1 pt，4 pt 圆角的底色。
    private func badge(_ title: String, color: String) -> some View {
        Text(title)
            .font(.system(size: 11))
            .lineLimit(1)
            .padding(.horizontal, 4)
            .padding(.vertical, 1)
            .foregroundStyle(AppPalette.color((selected ? "selected" : color) + "_badge_text_color"))
            .background(
                AppPalette.color((selected ? "selected" : color) + "_badge_background_color"),
                in: RoundedRectangle(cornerRadius: 4)
            )
    }
}

// MARK: - RefBadgeLayout

/// 一次测量每个标记，按顺序放置能容纳的前缀与省略号。
struct RefBadgeLayout: Layout {
    /// 本轮排版的宽度、每个子视图的位置与整体尺寸。
    struct Cache {
        /// 上一次使用的可用宽度。
        var width: CGFloat?

        /// 所有子视图的位置；隐藏标记使用零矩形并明确放置。
        var frames: [CGRect] = []

        /// 排版后的整体尺寸。
        var size = CGSize.zero
    }

    /// 标记之间的间距。
    private static let spacing = CGFloat(4)

    /// 宽度上限。
    let limit: CGFloat

    /// 在固定宽度下可以显示的前缀数量；省略号本身不计入数量。
    static func visibleCount(
        widths: [CGFloat],
        ellipsisWidth: CGFloat,
        limit: CGFloat,
        spacing: CGFloat = Self.spacing
    ) -> Int {
        guard !widths.isEmpty else {
            return 0
        }

        let allWidth = widths.reduce(0, +) + spacing * CGFloat(widths.count - 1)

        guard allWidth > limit else {
            return widths.count
        }

        var used: CGFloat = 0
        var count = 0

        for width in widths {
            let next = used + (count == 0 ? 0 : spacing) + width

            guard next + spacing + ellipsisWidth <= limit else {
                break
            }

            used = next
            count += 1
        }

        return count
    }

    /// 创建空的排版缓存。
    func makeCache(subviews _: Subviews) -> Cache {
        Cache()
    }

    /// 子视图内容变化时丢弃旧的测量结果。
    func updateCache(_ cache: inout Cache, subviews _: Subviews) {
        cache = Cache()
    }

    /// 标记在压过的提议下排出来的尺寸。
    func sizeThatFits(
        proposal: ProposedViewSize,
        subviews: Subviews,
        cache: inout Cache
    ) -> CGSize {
        layout(proposal: proposal, subviews: subviews, cache: &cache)
        return cache.size
    }

    /// 标记靠左、纵向居中；隐藏的子视图明确放到零矩形，避免落在默认位置。
    func placeSubviews(
        in bounds: CGRect,
        proposal _: ProposedViewSize,
        subviews: Subviews,
        cache: inout Cache
    ) {
        if cache.width != bounds.width {
            layout(
                proposal: ProposedViewSize(width: bounds.width, height: bounds.height),
                subviews: subviews,
                cache: &cache
            )
        }

        let hiddenOrigin = CGPoint(
            x: bounds.minX - max(bounds.width, 1) - 1,
            y: bounds.minY - max(bounds.height, 1) - 1
        )

        for (subview, frame) in zip(subviews, cache.frames) {
            guard !frame.isEmpty else {
                subview.place(at: hiddenOrigin, proposal: .zero)
                continue
            }

            subview.place(
                at: CGPoint(x: bounds.minX + frame.midX, y: bounds.minY + frame.midY),
                anchor: .center,
                proposal: ProposedViewSize(frame.size)
            )
        }
    }

    /// 测量、筛选并缓存所有标记的位置。
    ///
    /// - Parameters:
    ///   - proposal: 父布局给出的尺寸提议。
    ///   - subviews: HEAD、引用与省略号，省略号总在最后。
    ///   - cache: 本轮排版缓存。
    private func layout(
        proposal: ProposedViewSize,
        subviews: Subviews,
        cache: inout Cache
    ) {
        let width = min(proposal.width ?? limit, limit)
        let actualCount = max(0, subviews.count - 1)
        let idealSizes = subviews.map { $0.sizeThatFits(.unspecified) }
        let actualIdealWidths = idealSizes.prefix(actualCount).map(\.width)
        let ellipsisIdealWidth = idealSizes.last?.width ?? 0
        let shown = Self.visibleCount(
            widths: actualIdealWidths,
            ellipsisWidth: ellipsisIdealWidth,
            limit: width
        )

        var frames = Array(repeating: CGRect.zero, count: subviews.count)
        var x: CGFloat = 0
        var height: CGFloat = 0

        for index in 0 ..< shown {
            let size = CGSize(
                width: min(actualIdealWidths[index], width),
                height: idealSizes[index].height
            )
            frames[index] = CGRect(origin: CGPoint(x: x, y: 0), size: size)
            x += size.width
            height = max(height, size.height)

            if index < shown - 1 {
                x += Self.spacing
            }
        }

        if shown < actualCount {
            if shown > 0 {
                x += Self.spacing
            }

            frames[actualCount] = CGRect(
                origin: CGPoint(x: x, y: 0),
                size: CGSize(width: min(ellipsisIdealWidth, width), height: idealSizes[actualCount].height)
            )
            x += min(ellipsisIdealWidth, width)
            height = max(height, idealSizes[actualCount].height)
        }

        cache.width = width
        cache.frames = frames
        cache.size = CGSize(width: x, height: height)
    }

}

// MARK: - RepositoryHistoryState

extension RepositoryHistoryState {
    /// 指向这个提交的引用，取自最新的引用快照：HEAD 所在分支在前，其余按完整引用名倒序。
    ///
    /// - Parameter commitID: 提交的完整哈希。
    func decorations(of commitID: String) -> [RepositoryReference] {
        let source = referenceSource ?? self

        return source.snapshot?.decorations(
            of: commitID,
            headBranch: source.branch?.head.map { "refs/heads/" + $0 }
        ) ?? []
    }

    /// HEAD 是否指向这个提交。
    ///
    /// - Parameter commitID: 提交的完整哈希。
    func isHead(_ commitID: String) -> Bool {
        (referenceSource ?? self).branch?.oid == commitID
    }
}
