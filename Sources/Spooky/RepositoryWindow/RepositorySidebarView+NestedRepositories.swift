import AppKit
import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - Nested Repositories

extension RepositorySidebarView {
    /// 嵌套仓库行的身份前缀：选中嵌套仓库时主视图显示它的只读详情。
    static let nestedRepositoryRowPrefix = "nestedRepository:"

    /// Nested Repositories 分组：仅在当前仓库存在嵌套仓库时显示，按相对路径排列，过滤时按相对路径匹配。
    @ViewBuilder
    var nestedRepositoryGroup: some View {
        if !session.nestedRepositories.items.isEmpty {
            sidebarSection(.nestedRepositories) {
                ForEach(filteredNestedRepositories) {
                    nestedRepositoryRow($0)
                }
            } header: {
                Text(AppLocalization.text("nestedRepository.group"))
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
    }

    /// 分组里列出的嵌套仓库：过滤时只留相对路径匹配的。
    var filteredNestedRepositories: [NestedRepository] {
        session.nestedRepositories.items.filter {
            !isFiltering || SidebarRefTree.matches($0.relativePath, filter: filterText)
        }
    }

    /// 悬停提示：嵌套仓库名称与绝对路径；服务器仓库的路径带主机前缀。
    ///
    /// - Parameters:
    ///   - nestedRepository: 嵌套仓库。
    ///   - repository: 窗口显示的仓库。
    static func tooltip(
        of nestedRepository: NestedRepository,
        in repository: RepositoryLocation?
    ) -> String {
        let path = repository?.host.map { $0 + ":" + nestedRepository.path } ?? nestedRepository.path

        return AppLocalization.text("nestedRepository.tooltip", nestedRepository.name) + "\n"
            + AppLocalization.text("nestedRepository.tooltip.path", path)
    }

    /// 嵌套仓库行：单击显示只读详情，双击在本窗口打开。
    private func nestedRepositoryRow(_ nestedRepository: NestedRepository) -> some View {
        Label {
            Text(nestedRepository.name)
                .lineLimit(1)
        } icon: {
            Image(systemName: "rectangle.stack")
        }
        .help(Self.tooltip(of: nestedRepository, in: session.repository))
        .tag(Self.nestedRepositoryRowPrefix + nestedRepository.relativePath)
        .onDoubleClick { session.open(nestedRepository, in: .currentWindow) }
        .contextMenu {
            NestedRepositoryMenu(session: session, nestedRepository: nestedRepository)
        }
    }
}

// MARK: - NestedRepositoryMenu

/// 嵌套仓库的右键菜单：在本窗口、新标签页或新窗口打开，以及在 Finder、剪贴板路径与终端中集成操作。
struct NestedRepositoryMenu: View {
    /// 所在窗口的会话。
    let session: RepositorySession

    /// 嵌套仓库。
    let nestedRepository: NestedRepository

    /// 打开组与系统组，组间以分隔线隔开。
    var body: some View {
        Button(AppLocalization.text("nestedRepository.open.current")) {
            session.open(nestedRepository, in: .currentWindow)
        }

        Button(AppLocalization.text("nestedRepository.open.newTab")) {
            session.open(nestedRepository, in: .newTab)
        }

        Button(AppLocalization.text("nestedRepository.open.newWindow")) {
            session.open(nestedRepository, in: .newWindow)
        }

        Divider()

        systemItems
    }

    /// 嵌套仓库在 Finder 中显示（服务器仓库按挂载位置打开）、复制路径（服务器仓库带主机前缀）与在终端中打开。
    @ViewBuilder
    private var systemItems: some View {
        let location = session.location(of: nestedRepository)

        Button(AppLocalization.text("nestedRepository.reveal")) {
            if let url = session.finderURL(of: nestedRepository) {
                NSWorkspace.shared.activateFileViewerSelecting([url])
            }
        }
        .disabled(!session.canShowInFinder(nestedRepository))
        .help(session.finderUnavailableTip(of: nestedRepository) ?? "")

        Button(AppLocalization.text("action.copyPath")) {
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(location?.displayPath ?? nestedRepository.path, forType: .string)
        }
        .disabled(location == nil)

        Button(AppLocalization.text("action.openTerminal")) {
            if let location {
                session.onOpenInTerminal?(location)
            }
        }
        .disabled(location == nil)
    }
}
