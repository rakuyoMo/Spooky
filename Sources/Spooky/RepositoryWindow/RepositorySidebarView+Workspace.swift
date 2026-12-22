import SpookyMacAdapters
import SwiftUI

// MARK: - Workspace

extension RepositorySidebarView {
    /// Working Copy 行尾的标记：进行中的操作优先，其次是改动文件数；没有改动时不显示。
    enum WorkingCopyMarker: Equatable {
        /// 进行中操作的图标，没有 sequencer 的合并与单个摘取、反转用一个，变基与多个提交的摘取、反转用另一个。
        case operation(symbol: String)

        /// 改动文件数，不为零。
        case changes(Int)

        /// 按进行中的操作与工作区状态选择标记；状态还没有读到、没有操作也没有改动时为 nil。
        ///
        /// - Parameters:
        ///   - progress: 进行中的操作；没有时为 nil。
        ///   - status: 工作区状态；还没有读到时为 nil。
        static func current(progress: OperationProgress?, status: WorkingCopyStatus?) -> Self? {
            if let progress {
                return .operation(symbol: OperationBannerView.symbolName(progress))
            }

            guard let count = status?.entries.count, count > 0 else {
                return nil
            }

            return .changes(count)
        }
    }

    /// Workspace 分组：工作区、历史、储藏、请求、分支整理，视图设置打开 Show Reflog 时的 Reflog，以及仓库设置。
    var workspace: some View {
        sidebarSection(.workspace) {
            workingCopy
                .tag("workingCopy")
                .modifier(
                    RepositoryDropTarget(session: session, destination: .workingCopy, request: request)
                )

            Label(AppLocalization.text("history.title"), systemImage: "clock.fill").tag("history")

            // 工作区文件拖到这里保存部分储藏
            stashes
                .tag("stashes")
                .modifier(StashesDropTarget(session: session))

            // 选中远端对应 GitLab 时叫 Merge Requests
            Label {
                Text(session.pullRequestText("title"))
            } icon: {
                AppSymbolImage(name: AppSymbol.pullRequest)
            }
            .tag("pullRequests")

            Label(AppLocalization.text("review.title"), systemImage: "arrow.left.arrow.right.circle.fill")
                .tag("branchesReview")

            // 视图设置打开 Show Reflog 时才显示
            if showsReflog {
                Label(AppLocalization.text("reflog.title"), systemImage: "clock.arrow.circlepath")
                    .tag("reflog")
            }

            Label(AppLocalization.text("repositorySettings.title"), systemImage: "gearshape")
                .tag("settings")
        } header: {
            Text(AppLocalization.text("workspace.group"))
        }
    }
}

// MARK: - Private

extension RepositorySidebarView {
    /// Working Copy 行：加载时图标换成进度，行尾是标记；悬停提示写出本地 HEAD 与未提交的文件数。
    private var workingCopy: some View {
        HStack {
            Label {
                Text(AppLocalization.text("workspace.title"))
            } icon: {
                Image(systemName: "folder.fill")
                    .modifier(SidebarWorkingCopyProgress(session: session))
            }

            Spacer(minLength: 4)

            SidebarWorkingCopyAccessory(session: session)
        }
        .help(SidebarTooltip.workingCopy(session.status, host: session.repository?.host))
        .contextMenu {
            WorkingCopyMenu(
                session: session,
                request: request,
                copyPath: copyPath,
                revealFinder: revealFinder,
                openTerminal: openTerminal
            )
        }
    }

    /// 储藏入口；视图设置打开时带储藏个数，样式与工作区的改动数相同。
    private var stashes: some View {
        HStack {
            Label(AppLocalization.text("stash.title"), systemImage: "tray.full.fill")
            Spacer(minLength: 4)

            if showsStashCount, session.stashes.isLoaded {
                SidebarCountBadge(count: session.stashes.entries.count)
                    .accessibilityLabel(AppLocalization.text("stash.count", session.stashes.entries.count))
            }
        }
    }
}
