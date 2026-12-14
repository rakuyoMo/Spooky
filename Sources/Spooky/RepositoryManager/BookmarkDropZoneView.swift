import AppKit
import SwiftUI

// MARK: - BookmarkDropZoneView

/// 没有选中或选中文件夹时的拖放页：左右两栏各是一个虚线框和两个按钮，左栏添加仓库，右栏克隆仓库；
/// 底部一行是新建本机仓库与查找仓库的文字按钮。
///
/// 拖进本机文件夹时添加仓库，拖进远端地址时打开克隆对话框；整页都能放下，拖动经过时只亮与内容对应的那一栏。
/// 选中文件夹时仓库放进那个文件夹。
struct BookmarkDropZoneView: View {
    /// 所在窗口的仓库管理。
    let manager: RepositoryManagerController

    /// 拖动经过时要亮起的一栏；没有拖动经过时为 nil。
    @State
    private var target: DropKind?

    /// 两栏与底部一行在详情区居中，底色与选中书签时的详情页相同。
    var body: some View {
        VStack(spacing: 20) {
            // 先并排；并排放不下而上下排整个放得下时上下排；都放不下时仍并排，左右借用页边的留白
            ViewThatFits {
                sideBySide
                stacked
                sideBySide
            }

            footer
        }
        .padding(20)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color(nsColor: .controlBackgroundColor))
        .dropDestination(for: URL.self) { urls, _ in
            let folders = urls.filter {
                $0.isFileURL && ((try? $0.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) ?? false)
            }

            // 远端地址只取第一个，在克隆对话框里预填
            if folders.isEmpty, let remote = urls.first(where: { !$0.isFileURL }) {
                manager.cloneRepository(url: remote.absoluteString)
                return true
            }

            guard !folders.isEmpty else {
                return false
            }

            manager.addDropped(folders, into: manager.selectedFolder, at: nil)
            return true
        } isTargeted: { isTargeted in
            // 拖动的内容在系统的拖放剪贴板里：带本机文件地址的亮文件夹一栏，其余亮地址一栏
            let hasFiles = NSPasteboard(name: .drag).availableType(from: [.fileURL]) != nil
            target = isTargeted ? (hasFiles ? .folder : .address) : nil
        }
    }

    /// 两栏等宽等高并排。
    private var sideBySide: some View {
        EqualColumns(spacing: 24) {
            column(.folder)
            column(.address)
        }
    }

    /// 两栏上下排，按理想尺寸，栏宽取较宽的一栏。
    private var stacked: some View {
        VStack(spacing: 20) {
            column(.folder)
            column(.address)
        }
        .fixedSize()
    }

    /// 底部一行：新建本机仓库与查找仓库两个文字按钮，中间隔一个圆点；
    /// 圆点与上方中轴垂直对齐，两侧按钮紧挨圆点排开且不截断。
    private var footer: some View {
        CenteredSeparatorRow(spacing: 8) {
            Button(AppLocalization.text("bookmarks.create"), action: manager.createRepository)
                .accessibilityIdentifier("create-repository")

            Text(verbatim: "·")
                .foregroundStyle(.tertiary)
                .accessibilityHidden(true)

            Button(AppLocalization.text("scan.menu"), action: manager.scanRepositories)
                .accessibilityIdentifier("scan-repositories")
        }
        .buttonStyle(.link)
    }

    /// 一栏：虚线框下面是两个与框同宽的按钮，栏宽至少 200 pt，按钮文字更长时随文字放宽。
    ///
    /// - Parameter kind: 文件夹一栏添加本机或服务器仓库，地址一栏克隆 Git 或 SVN 仓库。
    private func column(_ kind: DropKind) -> some View {
        VStack(spacing: 8) {
            dropZone(kind)
                .padding(.bottom, 4)

            switch kind {
            case .folder:
                columnButton("bookmarks.add", identifier: "add-repository", action: manager.addRepositories)
                columnButton(
                    "action.addRemote",
                    identifier: "add-remote-repository",
                    action: manager.addServerRepository
                )

            case .address:
                columnButton("clone.menu", identifier: "clone-repository") { manager.cloneRepository() }
                columnButton("svn.clone", identifier: "clone-svn-repository", action: manager.cloneSVNRepository)
            }
        }
    }

    /// 虚线圆角框：图标下面是两行 15 pt 的提示，上下各留 28 pt；理想宽度 200 pt，
    /// 并排时随另一栏拉高，两个框一样大。
    ///
    /// - Parameter kind: 决定图标、提示，以及拖动经过时是否换成强调色。
    private func dropZone(_ kind: DropKind) -> some View {
        VStack(spacing: 8) {
            Image(systemName: kind.symbol)
                .font(.system(size: 44, weight: .ultraLight))
                .frame(height: 56)
                .accessibilityHidden(true)

            // 两行在同一段文字里，按默认行距排；栏宽不够时折行
            Text(kind.prompt)
                .fixedSize(horizontal: false, vertical: true)
        }
        .font(.system(size: 15))
        .foregroundStyle(Color.primary.opacity(0.25))
        .multilineTextAlignment(.center)
        .padding(.horizontal, 16)
        .padding(.vertical, 28)
        .frame(minWidth: 200, idealWidth: 200, maxWidth: .infinity, maxHeight: .infinity)
        .overlay {
            // 虚线 2 pt 粗、6 pt 实 8 pt 空，平时是 `bookmarks_drop_zone_border_color` 的灰色，拖动的内容与这一栏对应时换成强调色
            RoundedRectangle(cornerRadius: 24)
                .strokeBorder(
                    target == kind ? Color.accentColor : AppPalette.color("bookmarks_drop_zone_border_color"),
                    style: StrokeStyle(lineWidth: 2, dash: [6, 8])
                )
        }
        .accessibilityElement(children: .combine)
    }

    /// 撑满栏宽的按钮。
    ///
    /// - Parameters:
    ///   - key: 按钮文字的资源键，与 “+” 菜单里的同名项相同。
    ///   - identifier: 辅助功能标识。
    ///   - action: 点按后打开的对话框。
    private func columnButton(_ key: String, identifier: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(AppLocalization.text(key))
                .frame(maxWidth: .infinity)
        }
        .accessibilityIdentifier(identifier)
    }
}

// MARK: - DropKind

/// 拖放页的两栏：本机文件夹添加为仓库，远端地址打开克隆对话框。
private enum DropKind {
    /// 本机文件夹。
    case folder

    /// 远端仓库的地址。
    case address

    /// 框里的图标：文件夹或链接，右下角带加号。
    var symbol: String {
        switch self {
        case .folder: "folder.badge.plus"
        case .address: "link.badge.plus"
        }
    }

    /// 框里的两行提示：先说拖进什么，再说会做什么。
    var prompt: String {
        switch self {
        case .folder:
            AppLocalization.text("bookmarks.dropZone.folder.title")
                + "\n"
                + AppLocalization.text("bookmarks.dropZone.folder.subtitle")

        case .address:
            AppLocalization.text("bookmarks.dropZone.address.title")
                + "\n"
                + AppLocalization.text("bookmarks.dropZone.address.subtitle")
        }
    }
}

// MARK: - EqualColumns

/// 几栏并排且一样宽、一样高：栏宽取各栏理想宽度中最大的一个，栏高按这个宽度取最高的一栏，矮的一栏由虚线框补齐。
private struct EqualColumns: Layout {
    /// 相邻两栏之间的距离。
    let spacing: CGFloat

    /// 总宽是各栏等宽加上栏间距，总高是最高的一栏；不随提议的尺寸伸缩。
    func sizeThatFits(proposal _: ProposedViewSize, subviews: Subviews, cache _: inout ()) -> CGSize {
        let column = columnSize(of: subviews)
        let count = CGFloat(subviews.count)

        return CGSize(width: column.width * count + spacing * max(count - 1, 0), height: column.height)
    }

    /// 从左到右顶端对齐摆放，每栏都按同一个尺寸提议。
    func placeSubviews(in bounds: CGRect, proposal _: ProposedViewSize, subviews: Subviews, cache _: inout ()) {
        let column = columnSize(of: subviews)
        var x = bounds.minX

        for subview in subviews {
            subview.place(at: CGPoint(x: x, y: bounds.minY), proposal: ProposedViewSize(column))
            x += column.width + spacing
        }
    }

    /// 栏宽是各栏理想宽度的最大值；栏高按这个栏宽量出各栏的高度，取最大值。
    private func columnSize(of subviews: Subviews) -> CGSize {
        let width = subviews.map { $0.sizeThatFits(.unspecified).width }.max() ?? 0
        let height = subviews.map { $0.sizeThatFits(ProposedViewSize(width: width, height: nil)).height }.max() ?? 0

        return CGSize(width: width, height: height)
    }
}

// MARK: - CenteredSeparatorRow

/// 让中间分隔符优先落在自身水平中心的三项布局：左右两项与分隔符按理想宽度紧挨排开；
/// 宽裕时按较宽一侧对称留白使分隔符对齐中轴，窄到放不下对称宽度时在允许范围内偏离中心，避免按钮文字截断。
struct CenteredSeparatorRow: Layout {
    /// 分隔符与左右两项之间的水平间距。
    let spacing: CGFloat

    /// 宽裕时返回对称宽度以对齐中轴；窄于对称宽度时至少保留三项自然总宽，避免文字被截断。
    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache _: inout ()) -> CGSize {
        guard subviews.count == 3 else {
            return .zero
        }

        let sizes = measure(subviews)
        let sideWidth = max(sizes.leading.width, sizes.trailing.width)
        let symmetricWidth = sideWidth * 2 + spacing * 2 + sizes.separator.width
        let naturalWidth = sizes.leading.width + sizes.trailing.width + spacing * 2 + sizes.separator.width
        let height = max(sizes.leading.height, sizes.separator.height, sizes.trailing.height)

        if let proposedWidth = proposal.width, proposedWidth < symmetricWidth {
            return CGSize(width: max(naturalWidth, proposedWidth), height: height)
        }

        return CGSize(width: symmetricWidth, height: height)
    }

    /// 优先把分隔符放在容器水平中心，容器偏窄时限制在左右两项都不越界的区间内。
    func placeSubviews(in bounds: CGRect, proposal _: ProposedViewSize, subviews: Subviews, cache _: inout ()) {
        guard subviews.count == 3 else {
            return
        }

        let sizes = measure(subviews)
        let naturalWidth = sizes.leading.width + sizes.trailing.width + spacing * 2 + sizes.separator.width
        let centerX = bounds.midX

        let minCenterX = bounds.minX + sizes.leading.width + spacing + sizes.separator.width / 2
        let maxCenterX = bounds.maxX - sizes.trailing.width - spacing - sizes.separator.width / 2

        let separatorCenterX =
            if minCenterX <= maxCenterX {
                min(max(centerX, minCenterX), maxCenterX)
            } else {
                // 容器比自然总宽还窄时按自然宽度居中顺排，保证三项间距不互相压叠
                bounds.midX - naturalWidth / 2 + sizes.leading.width + spacing + sizes.separator.width / 2
            }

        subviews[0].place(
            at: CGPoint(x: separatorCenterX - sizes.separator.width / 2 - spacing, y: bounds.midY),
            anchor: .trailing,
            proposal: ProposedViewSize(sizes.leading)
        )

        subviews[1].place(
            at: CGPoint(x: separatorCenterX, y: bounds.midY),
            anchor: .center,
            proposal: ProposedViewSize(sizes.separator)
        )

        subviews[2].place(
            at: CGPoint(x: separatorCenterX + sizes.separator.width / 2 + spacing, y: bounds.midY),
            anchor: .leading,
            proposal: ProposedViewSize(sizes.trailing)
        )
    }

    /// 按无约束提议分别测量左项、分隔符与右项的理想尺寸。
    private func measure(_ subviews: Subviews) -> (leading: CGSize, separator: CGSize, trailing: CGSize) {
        (
            leading: subviews[0].sizeThatFits(.unspecified),
            separator: subviews[1].sizeThatFits(.unspecified),
            trailing: subviews[2].sizeThatFits(.unspecified)
        )
    }
}
