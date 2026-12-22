import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - HistoryGraphView

/// 每行一个原生画布，线段跨行拼接，点击穿透给列表。
///
/// 提交行画出本行的线段与圆点；日期分组行只画从上一行穿到下一行的竖线。
struct HistoryGraphView: NSViewRepresentable {
    /// 14 pt 列距、2 pt 线宽与 8 pt 圆点的原生绘制。
    final class GraphCanvas: NSView {
        /// 当前节点和轨道的配色。
        var theme = WindowTheme.graphite

        /// 提交行的模型；分组行为 nil。
        var row: CommitGraphRow?

        /// 分组行穿过的线：取下一个提交上沿进入的线段，按它们的上沿列画竖线。
        var passing: [CommitGraphSegment] = []

        /// 圆点中心距画布顶的距离；nil 时在画布正中。
        var dotCenter: CGFloat?

        /// 上沿接上一提交，采用从上向下的坐标系。
        override var isFlipped: Bool { true }

        /// 图不接管点击，列表保留选择和双击语义。
        override func hitTest(_: NSPoint) -> NSView? { nil }

        /// 外观切换后重新绘制命名色与气泡颜色。
        override func viewDidChangeEffectiveAppearance() {
            super.viewDidChangeEffectiveAppearance()

            needsDisplay = true
        }

        /// 线段换列时在中间三分之一使用贝塞尔过渡。
        override func draw(_: NSRect) {
            for segment in passing {
                let x = CGFloat(segment.start) * 14 + 9
                let path = NSBezierPath()
                path.lineWidth = 2
                path.move(to: NSPoint(x: x, y: 0))
                path.line(to: NSPoint(x: x, y: bounds.height))
                color(of: segment).setStroke()
                path.stroke()
            }

            guard let row else { return }

            let center = dotCenter ?? bounds.midY

            for segment in row.segments {
                let start = NSPoint(
                    x: CGFloat(segment.start) * 14 + 9,
                    y: segment.startsAtCommit ? center : 0
                )
                let end = NSPoint(
                    x: CGFloat(segment.end) * 14 + 9,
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
                color(of: segment).setStroke()
                path.stroke()
            }

            // 发光描边围住实心底，遮住经过节点的轨道。
            let dot = NSBezierPath(
                ovalIn: NSRect(x: CGFloat(row.column) * 14 + 5, y: center - 4, width: 8, height: 8)
            )
            NSGraphicsContext.saveGraphicsState()
            if theme == .neon {
                let glow = NSShadow()
                glow.shadowColor = theme.accentColor.withAlphaComponent(0.6)
                glow.shadowBlurRadius = 5
                glow.shadowOffset = .zero
                glow.set()
            }
            dot.lineWidth = 3
            theme.accentColor.setStroke()
            dot.stroke()
            NSGraphicsContext.restoreGraphicsState()
            theme.surfaceColor.setFill()
            dot.fill()
        }

        /// 十条泳道颜色按命名色循环，深浅外观由命名色自动切换。
        private func color(of segment: CommitGraphSegment) -> NSColor {
            let names = ["gray", "blue", "pink", "green", "yellow", "orange", "indigo", "red", "teal", "purple"]
            let lane = names[segment.line % 10]
            return lane == "blue" ? theme.accentColor : AppPalette.nsColor(lane + "_history_graph_line_color")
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
        return CGFloat(columns) * 14 + 9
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
        let changed = view.row != row || view.passing != passing || view.dotCenter != dotCenter || view.theme != WindowTheme
            .current
        view.theme = WindowTheme.current

        view.row = row
        view.passing = passing
        view.dotCenter = dotCenter

        if changed {
            view.needsDisplay = true
        }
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
