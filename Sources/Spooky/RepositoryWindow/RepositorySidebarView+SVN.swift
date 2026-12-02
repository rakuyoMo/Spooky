import SpookyMacAdapters
import SwiftUI

// MARK: - SVN

extension RepositorySidebarView {
    /// SVN 跟踪引用与 Git 远端分组分开呈现；同名远端也使用各自的命令。
    @ViewBuilder
    var svnBranches: some View {
        if !session.svnRemotes.isEmpty {
            sidebarSection(.svn) {
                ForEach(session.svnRemotes) { remote in
                    DisclosureGroup(isExpanded: isExpanded(svnNode(for: remote))) {
                        svnReferences(remote)
                    } label: {
                        HStack {
                            Label(remote.id, systemImage: "network")
                                .help(
                                    ([remote.url] + remote.mappings.map(\.path).filter { !$0.isEmpty })
                                        .joined(separator: "\n")
                                )

                            Spacer(minLength: 4)

                            Menu {
                                svnActions(remote)
                            } label: {
                                Image(systemName: "ellipsis.circle")
                            }
                            .menuStyle(.borderlessButton)
                            .menuIndicator(.hidden)
                            .fixedSize()
                            .accessibilityLabel(AppLocalization.text("svn.actions", remote.id))
                        }
                        .contextMenu { svnActions(remote) }
                    }
                }
            } header: {
                Text(AppLocalization.text("svn.remotes"))
            }
        }
    }

    /// 各 SVN 引用的滚动位置，将展开状态和 Git 远端区分开。
    var svnPaths: [(reference: String, path: [SidebarNodeID])] {
        session.svnRemotes.flatMap { remote in
            svnTrackingReferences(for: remote).map { ($0.id, [svnNode(for: remote), svnNode(for: remote, ref: $0)]) }
        }
    }

    /// SVN 的分支和标签跟踪引用点击后用于浏览历史。
    private func svnReferences(_ remote: SVNRemote) -> some View {
        ForEach(svnTrackingReferences(for: remote)) { ref in
            let node = svnNode(for: remote, ref: ref)

            branchRow(ref, name: ref.name)
                .tag(ref.id)
                .id(node)
                .background { SidebarRevealAnchor(id: node) }
        }
    }

    /// SVN 操作固定接收该行的远端标识，发布前需要确认实际目标。
    @ViewBuilder
    private func svnActions(_ remote: SVNRemote) -> some View {
        Button(AppLocalization.text("svn.fetch")) { session.perform(.svn(.fetch, remote: remote.id)) }
            .disabled(!session.canUseSVN(.fetch, on: remote.id))

        Button(AppLocalization.text("svn.update")) { session.perform(.svn(.update, remote: remote.id)) }
            .disabled(!session.canUseSVN(.update, on: remote.id))

        Button(AppLocalization.text("svn.publish")) { session.confirmSVNPublish(to: remote.id) }
            .disabled(!session.canUseSVN(.publish, on: remote.id))

        if session.pendingSVNRemote == remote.id {
            Button(AppLocalization.text("svn.verify")) { session.perform(.svn(.verify, remote: remote.id)) }
                .disabled(!session.canUseSVN(.verify, on: remote.id))
        }
    }

    /// 当前 SVN 远端映射到的引用，按侧边栏的搜索内容筛选。
    private func svnTrackingReferences(for remote: SVNRemote) -> [RepositoryReference] {
        session.history.snapshot?.references.filter { ref in
            remote.trackedReferences.contains(ref.id)
                && (!isFiltering || SidebarRefTree.matches(ref.name, filter: filterText))
        } ?? []
    }

    /// 给 SVN 远端或引用生成可持久化的滚动身份。
    private func svnNode(for remote: SVNRemote, ref: RepositoryReference? = nil) -> SidebarNodeID {
        SidebarNodeID(value: "svn:\(remote.id.count):" + remote.id + (ref?.id ?? ""))
    }
}
