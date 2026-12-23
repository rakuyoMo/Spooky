import SpookyMacAdapters
import SwiftUI

// MARK: - PullRequestConflictIcon

/// 请求列表行里的紧凑合并冲突警示图标，仅在存在冲突时显示。
struct PullRequestConflictIcon: View {
    /// 橙红色警示色。
    fileprivate static let conflictColor = Color(red: 0.90, green: 0.32, blue: 0.10)

    /// 请求的合并冲突状态。
    let status: PullRequestConflictStatus

    /// 仅当状态为 `.conflicts` 时渲染 12 pt 警示三角图标。
    var body: some View {
        if status == .conflicts {
            let help = AppLocalization.text("pullRequests.conflicts.rowHelp")

            Image(systemName: "exclamationmark.triangle.fill")
                .font(.system(size: 12))
                .foregroundStyle(Self.conflictColor)
                .help(help)
                .accessibilityLabel(help)
        }
    }
}

// MARK: - PullRequestConflictBadge

/// 请求详情顶栏的合并冲突状态胶囊徽标，仅在打开且状态明确时渲染。
struct PullRequestConflictBadge: View {
    /// 当前显示的请求。
    let request: PullRequest

    /// 当前有效的合并冲突状态。
    let status: PullRequestConflictStatus

    /// 仅在请求处于打开状态且冲突状态不为 `.unknown` 时显示胶囊徽标。
    var body: some View {
        if request.state == .open, status != .unknown {
            HStack(spacing: 4) {
                Image(systemName: symbol)
                    .font(.system(size: 10, weight: .semibold))

                Text(title)
                    .font(.system(size: 11, weight: .medium))
                    .lineLimit(1)
            }
            .foregroundStyle(foreground)
            .padding(.horizontal, 7)
            .padding(.vertical, 2)
            .background(Capsule().fill(background))
            .overlay {
                if let borderColor {
                    Capsule().strokeBorder(borderColor, lineWidth: 1)
                }
            }
            .fixedSize()
            .accessibilityElement(children: .combine)
        }
    }
}

// MARK: - Styling

extension PullRequestConflictBadge {
    /// 各冲突状态对应的系统符号。
    private var symbol: String {
        switch status {
        case .conflicts: "exclamationmark.triangle.fill"
        case .clean: "checkmark.circle"
        case .checking, .unknown: "clock"
        }
    }

    /// 各冲突状态对应的本地化文案。
    private var title: String {
        switch status {
        case .conflicts: AppLocalization.text("pullRequests.conflicts.badge")
        case .clean: AppLocalization.text("pullRequests.conflicts.clean")
        case .checking, .unknown: AppLocalization.text("pullRequests.conflicts.checking")
        }
    }

    /// 图标与文字的前景色。
    private var foreground: Color {
        switch status {
        case .conflicts: PullRequestConflictIcon.conflictColor
        case .clean: .green
        case .checking, .unknown: .secondary
        }
    }

    /// 胶囊底色。
    private var background: Color {
        switch status {
        case .conflicts: PullRequestConflictIcon.conflictColor.opacity(0.14)
        case .clean: .green.opacity(0.12)
        case .checking, .unknown: Color.secondary.opacity(0.12)
        }
    }

    /// 胶囊描边色，仅存在冲突时绘制醒目橙红描边。
    private var borderColor: Color? {
        guard status == .conflicts else {
            return nil
        }

        return PullRequestConflictIcon.conflictColor.opacity(0.45)
    }
}
