import SpookyMacAdapters
import SwiftUI

// MARK: - Submodules

extension RepositorySidebarView {
    /// 子模块行的身份前缀：选中子模块时主视图显示它的状态与配置。
    static let submoduleRowPrefix = "submodule:"

    /// Submodules 分组：只在存在子模块时出现，按路径排列，过滤时按名称匹配。
    @ViewBuilder
    var submoduleGroup: some View {
        if !session.submodules.items.isEmpty {
            sidebarSection(.submodules) {
                ForEach(filteredSubmodules) {
                    submoduleRow($0)
                }
            } header: {
                Text(AppLocalization.text("submodule.group"))
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .contextMenu {
                        Button(AppLocalization.text("submodule.add.menu")) {
                            session.requestSubmodule(.add)
                        }
                        .disabled(!session.canWrite)
                    }
            }
        }
    }

    /// 分组里列出的子模块：过滤时只留名称匹配的。
    var filteredSubmodules: [Submodule] {
        session.submodules.items.filter { !isFiltering || SidebarRefTree.matches($0.name, filter: filterText) }
    }

    /// 子模块行：单击显示详情，双击当仓库打开，右键是子模块的操作。
    private func submoduleRow(_ submodule: Submodule) -> some View {
        SubmoduleSidebarRow(
            submodule: submodule,
            summary: session.submodules.summaries[submodule.path]
        )
        .tag(Self.submoduleRowPrefix + submodule.path)
        .onDoubleClick { session.open(submodule) }
        .appKitContextMenu { SubmoduleMenu.menu(session: session, submodule: submodule) }
    }
}

// MARK: - SubmoduleSidebarRow

/// 子模块行：图标、名称，以及本地改动数与相对指针的领先、落后徽标；没有检出时变淡，配置不完整或地址需要同步时换成错误图标。
private struct SubmoduleSidebarRow: View {
    /// 子模块。
    let submodule: Submodule

    /// 工作区概况；没有检出或读不到时为 nil。
    let summary: SubmoduleSummary?

    /// 名称在左、徽标在右。
    var body: some View {
        HStack(spacing: 4) {
            Label {
                Text(submodule.name)
                    .lineLimit(1)
            } icon: {
                // 平时与其它行一样用强调色，有问题时换成黄色的告警图标
                if hasProblem {
                    Image(systemName: "exclamationmark.triangle.fill")
                        .foregroundStyle(Color.yellow)
                } else {
                    Image(systemName: "shippingbox")
                }
            }
            .opacity(submodule.state == .uninitialized || !submodule.isValid ? 0.5 : 1)

            Spacer(minLength: 4)

            if let changes = summary?.changes, changes > 0 {
                SidebarCountBadge(count: changes)
                    .accessibilityLabel(AppLocalization.text("workspace.changed", changes))
            }

            if !segments.isEmpty {
                SidebarBadge(segments: segments)
            }
        }
        .help(tooltip)
    }

    /// 配置不完整或地址需要同步。
    private var hasProblem: Bool {
        !submodule.isValid || submodule.needsSynchronizing
    }

    /// 检出的提交相对指针领先、落后的提交数。
    private var segments: [SidebarBadgeSegment] {
        guard let summary, submodule.state == .updated else {
            return []
        }

        return (summary.ahead > 0 ? [.ahead(summary.ahead)] : []) + (summary.behind > 0 ? [.behind(summary.behind)] : [])
    }

    /// 悬停提示：子模块名与地址。
    private var tooltip: String {
        let name = AppLocalization.text("submodule.tooltip", submodule.name)

        guard let url = submodule.url else {
            return name
        }

        return name + "\n" + AppLocalization.text("submodule.tooltip.url", url)
    }
}
