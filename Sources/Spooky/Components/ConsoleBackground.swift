import SwiftUI

// MARK: - ConsoleBackground

/// 仓库导航与空状态的网格底色，中心的光晕沿网格向外淡出。
struct ConsoleBackground: View {
    /// 网格只在背景绘制，文本与操作控件位于上层。
    var body: some View {
        let theme = WindowTheme.current
        theme.surface
            .overlay {
                if theme == .neon {
                    grid
                }
            }
            .allowsHitTesting(false)
    }

    /// 霓虹主题的网格与中心光晕。
    private var grid: some View {
        let accent = WindowTheme.neon.accent
        return Canvas { context, size in
            var grid = Path()
            for x in stride(from: 0, to: size.width, by: 32) {
                grid.move(to: CGPoint(x: x, y: 0))
                grid.addLine(to: CGPoint(x: x, y: size.height))
            }
            for y in stride(from: 0, to: size.height, by: 32) {
                grid.move(to: CGPoint(x: 0, y: y))
                grid.addLine(to: CGPoint(x: size.width, y: y))
            }
            context.stroke(grid, with: .color(accent.opacity(0.065)), lineWidth: 0.5)
        }
        .background(RadialGradient(
            colors: [accent.opacity(0.075), .clear],
            center: .center,
            startRadius: 0,
            endRadius: 420
        ))
    }
}

// MARK: - LinearGradient

extension LinearGradient {
    /// 仓库分栏的标题底色，左侧强调当前引用与文件名。
    @MainActor
    static var repositoryBar: LinearGradient {
        LinearGradient(
            colors: [WindowTheme.current.accent.opacity(0.11), .clear],
            startPoint: .leading,
            endPoint: .trailing
        )
    }
}
