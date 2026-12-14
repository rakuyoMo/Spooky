import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - HistoryGraphView

/// 每行一个原生画布，线段跨行拼接，点击穿透给列表。
///
/// 提交行画出本行的线段与圆点；日期分组行只画从上一行穿到下一行的竖线。
struct HistoryGraphView: NSViewRepresentable {
    /// 10 pt 列距、2 pt 线宽与 7 pt 圆点的原生绘制。
    final class GraphCanvas: NSView {
        /// 提交行的模型；分组行为 nil。
        var row: CommitGraphRow?

        /// 分组行穿过的线：取下一个提交上沿进入的线段，按它们的上沿列画竖线。
        var passing: [CommitGraphSegment] = []

        /// 圆点中心距画布顶的距离；nil 时在画布正中。
        var dotCenter: CGFloat?

        /// 线段几何缓存的高度；高度或图模型变化时重新生成路径。
        private var cachedHeight = -CGFloat.greatestFiniteMagnitude

        /// 线段几何缓存的圆点中心。
        private var cachedCenter = -CGFloat.greatestFiniteMagnitude

        /// 线段几何缓存对应的提交图。
        private var cachedRow: CommitGraphRow?

        /// 线段几何缓存对应的跨行线。
        private var cachedPassing: [CommitGraphSegment] = []

        /// 已生成的跨行线路径与颜色线号。
        private var cachedPassingPaths: [(path: NSBezierPath, line: Int)] = []

        /// 已生成的提交行路径与颜色线号。
        private var cachedRowPaths: [(path: NSBezierPath, line: Int)] = []

        /// 已生成的提交圆点路径。
        private var cachedDot: NSBezierPath?

        /// 十条泳道的命名色，绘制时仍重新取色以响应外观切换。
        private static let lineColorNames = [
            "gray", "blue", "pink", "green", "yellow",
            "orange", "indigo", "red", "teal", "purple",
        ]

        /// 上沿接上一提交，采用从上向下的坐标系。
        override var isFlipped: Bool { true }

        /// 图不接管点击，列表保留选择和双击语义。
        override func hitTest(_: NSPoint) -> NSView? { nil }

        /// 线段换列时在中间三分之一使用贝塞尔过渡。
        override func draw(_: NSRect) {
            preparePathsIfNeeded()

            for segment in cachedPassingPaths {
                Self.color(for: segment.line).setStroke()
                segment.path.stroke()
            }

            for segment in cachedRowPaths {
                Self.color(for: segment.line).setStroke()
                segment.path.stroke()
            }

            guard let cachedDot else { return }

            // 圆点最后覆盖连接线，外圈厚度为 1.5 pt。
            AppPalette.nsColor("repository_history_commit_bubble_border_color").setStroke()
            cachedDot.stroke()
            AppPalette.nsColor("repository_history_commit_bubble_bg_color").setFill()
            cachedDot.fill()
        }

        /// 十条泳道颜色按命名色循环，深浅外观由命名色自动切换。
        private static func color(for line: Int) -> NSColor {
            AppPalette.nsColor(lineColorNames[line % lineColorNames.count] + "_history_graph_line_color")
        }

        /// 仅在行模型或行高变化时生成路径，滚动暴露同一行时直接复用几何结果。
        private func preparePathsIfNeeded() {
            let center = dotCenter ?? bounds.midY

            guard
                cachedHeight != bounds.height
                    || cachedCenter != center
                    || cachedRow != row
                    || cachedPassing != passing
            else {
                return
            }

            cachedHeight = bounds.height
            cachedCenter = center
            cachedRow = row
            cachedPassing = passing

            cachedPassingPaths = passing.map { segment in
                let x = CGFloat(segment.start) * 10 + 7
                let path = NSBezierPath()
                path.lineWidth = 2
                path.move(to: NSPoint(x: x, y: 0))
                path.line(to: NSPoint(x: x, y: bounds.height))
                return (path: path, line: segment.line)
            }

            guard let row else {
                cachedRowPaths = []
                cachedDot = nil
                return
            }

            cachedRowPaths = row.segments.map { segment in
                let start = NSPoint(
                    x: CGFloat(segment.start) * 10 + 7,
                    y: segment.startsAtCommit ? center : 0
                )
                let end = NSPoint(
                    x: CGFloat(segment.end) * 10 + 7,
                    y: segment.endsAtCommit ? center : bounds.height
                )
                let distance = (end.y - start.y) / 3
                let path = NSBezierPath()
                path.lineWidth = 2
                path.move(to: start)
                path.line(to: NSPoint(x: start.x, y: start.y + distance))
                path.curve(
                    to: NSPoint(x: end.x, y: end.y - distance),
                    controlPoint1: NSPoint(x: start.x, y: start.y + distance * 1.5),
                    controlPoint2: NSPoint(x: end.x, y: end.y - distance * 1.5)
                )
                path.line(to: end)
                return (path: path, line: segment.line)
            }

            cachedDot = NSBezierPath(
                ovalIn: NSRect(
                    x: CGFloat(row.column) * 10 + 3.5,
                    y: center - 3.5,
                    width: 7,
                    height: 7
                )
            )
            cachedDot?.lineWidth = 3
        }
    }

    /// 提交行的模型；分组行为 nil。
    let row: CommitGraphRow?

    /// 分组行穿过的线。
    let passing: [CommitGraphSegment]

    /// 圆点中心距行顶的距离；nil 时在行的正中。
    let dotCenter: CGFloat?

    /// 画布宽度：提交行按本行的列数，分组行按穿过的最右一列，没有线穿过时也按一列排。
    var width: CGFloat {
        let columns = row?.columnCount ?? max(passing.map(\.start).max().map { $0 + 1 } ?? 0, 1)
        return CGFloat(columns) * 10 + 7
    }

    /// 提交行的图。
    ///
    /// - Parameters:
    ///   - row: 本行的线段与圆点。
    ///   - dotCenter: 圆点中心距行顶的距离；nil 时在行的正中。
    init(row: CommitGraphRow, dotCenter: CGFloat?) {
        self.row = row
        self.dotCenter = dotCenter
        passing = []
    }

    /// 分组行的竖线，取下一个提交上沿进入的线段。
    init(passingInto next: CommitGraphRow?) {
        row = nil
        dotCenter = nil
        passing = next?.segments.filter { !$0.startsAtCommit } ?? []
    }

    /// 建立轻量画布。
    func makeNSView(context _: Context) -> GraphCanvas { GraphCanvas() }

    /// 分页只更新对应行的几何模型。
    func updateNSView(_ view: GraphCanvas, context _: Context) {
        view.row = row
        view.passing = passing
        view.dotCenter = dotCenter
        view.needsDisplay = true
    }
}

// MARK: - HistoryGroupRow

/// 按日期分组时一组的标题行：图照常画穿过的线，标题全大写、11 pt 次要色、垂直居中。
struct HistoryGroupRow: View {
    /// 穿过本行的提交图；不显示提交图时为 nil。
    let graph: HistoryGraphView?

    /// 组的标题。
    let title: String

    /// 图在最左侧，标题距图 8 pt；不显示提交图时标题与提交行的内容一样距行首 8 pt。
    var body: some View {
        HStack(spacing: 8) {
            if let graph {
                graph
                    .frame(width: graph.width)
                    .accessibilityHidden(true)
            }

            Text(title.uppercased())
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
                .lineLimit(1)

            Spacer(minLength: 0)
        }
        .padding(.leading, graph == nil ? 8 : 0)
        .padding(.trailing, 8)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isHeader)
    }
}
