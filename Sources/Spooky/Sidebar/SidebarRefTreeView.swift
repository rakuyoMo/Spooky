import SpookyDomain
import SwiftUI

// MARK: - SidebarRefTreeView

/// 侧边栏里一组引用的树：文件夹是可展开、不可选中的行，引用行与文件夹行由调用方生成。
struct SidebarRefTreeView<Row: View, Folder: View>: View {
    /// 这一级的节点。
    let nodes: [SidebarRefNode]

    /// 文件夹的展开状态；过滤时由调用方固定为展开。
    let isExpanded: (SidebarNodeID) -> Binding<Bool>

    /// 引用节点的行。
    @ViewBuilder
    let row: (SidebarRefNode) -> Row

    /// 文件夹节点的标签，调用方可以给它加上拖放落点。
    @ViewBuilder
    let folder: (SidebarRefNode) -> Folder

    /// 文件夹递归展开子节点；引用行可以是程序化定位的目标。
    var body: some View {
        ForEach(nodes) { node in
            if node.isFolder {
                DisclosureGroup(isExpanded: isExpanded(node.id)) {
                    Self(nodes: node.children, isExpanded: isExpanded, row: row, folder: folder)
                } label: {
                    folder(node)
                }
            } else {
                row(node)
                    .background { SidebarRevealAnchor(id: node.id) }
            }
        }
    }
}

extension SidebarRefTreeView where Folder == SidebarFolderLabel {
    /// 文件夹只显示图标与名字的树。
    init(
        nodes: [SidebarRefNode],
        isExpanded: @escaping (SidebarNodeID) -> Binding<Bool>,
        @ViewBuilder row: @escaping (SidebarRefNode) -> Row
    ) {
        self.init(nodes: nodes, isExpanded: isExpanded, row: row) { SidebarFolderLabel(name: $0.name) }
    }
}

// MARK: - SidebarFolderLabel

/// 按 “/” 折叠出的文件夹行：文件夹图标与名字，不可选中；收起时里面有当前分支，右侧带 HEAD 徽标。
struct SidebarFolderLabel: View {
    /// 文件夹这一级的名字。
    let name: String

    /// 右侧胶囊徽标的各段；为空时不显示徽标。
    var badge: [SidebarBadgeSegment] = []

    /// 名字过长时截断，徽标靠右。
    var body: some View {
        HStack(spacing: 4) {
            Label(name, systemImage: "folder")
                .lineLimit(1)

            if !badge.isEmpty {
                Spacer(minLength: 4)

                SidebarBadge(segments: badge)
            }
        }
        .selectionDisabled()
    }
}
