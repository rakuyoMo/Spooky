import AppKit
import SpookyMacAdapters
import SwiftUI
import UniformTypeIdentifiers

// MARK: - CommitTreeView

/// 提交的文件树：单列文件名，22 pt 行高、16 pt 缩进；右键查看、恢复、导出与归档所选条目。
struct CommitTreeView: View {
    /// 树的读取状态。
    @Bindable
    var tree: CommitTreeState

    /// 当前仓库会话。
    let session: RepositorySession

    /// 树所属的提交。
    let commit: HistoryCommit

    /// 根目录读取前显示进度，失败时可重试。
    var body: some View {
        Group {
            if let failure = tree.failure {
                FailureDetailsView(failure: failure) { Task { await reload() } }
                    .padding(20)
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
            } else {
                List(tree.rows, selection: $tree.selection) { row in
                    rowView(row)
                        .tag(row.id)
                }
                .listStyle(.plain)
                .environment(\.defaultMinListRowHeight, 22)
                .contextMenu(forSelectionType: String.self) { paths in
                    CommitTreeMenu(session: session, commit: commit, entries: entries(paths))
                } primaryAction: { paths in
                    open(paths)
                }
            }
        }
        .task(id: commit.id) {
            guard session.isConnected else {
                return
            }

            await tree.open(commit, location: session.repository) { objectID, directory in
                try await session.treeEntries(ofTree: objectID, in: directory)
            }
        }
    }

    /// 目录用文件夹图标，子模块用仓库图标，文件按扩展名取系统图标。
    private static func icon(for entry: TreeEntry) -> NSImage {
        if entry.isDirectory {
            return NSWorkspace.shared.icon(for: .folder)
        }

        if entry.isSubmodule {
            return NSImage(systemSymbolName: "shippingbox", accessibilityDescription: nil) ?? NSImage()
        }

        let type = UTType(filenameExtension: URL(fileURLWithPath: entry.path).pathExtension) ?? .data
        return NSWorkspace.shared.icon(for: type)
    }

    /// 一行：缩进、目录的展开按钮、图标与名称。
    private func rowView(_ row: CommitTreeState.Row) -> some View {
        HStack(spacing: 4) {
            Color.clear.frame(width: CGFloat(row.depth) * 16, height: 1)

            if row.entry.isDirectory {
                Button {
                    open([row.id])
                } label: {
                    Image(systemName: tree.isExpanded(row.entry) ? "chevron.down" : "chevron.right")
                        .font(.system(size: 9, weight: .semibold))
                        .frame(width: 12)
                }
                .buttonStyle(.borderless)
                .accessibilityLabel(AppLocalization.text(tree.isExpanded(row.entry) ? "tree.collapse" : "tree.expand"))
            } else {
                Color.clear.frame(width: 12, height: 1)
            }

            Image(nsImage: Self.icon(for: row.entry))
                .resizable()
                .frame(width: 16, height: 16)
                .accessibilityHidden(true)

            Text(RepositorySession.fileName(row.entry.path))
                .font(.system(size: 13))
                .lineLimit(1)
                .truncationMode(.middle)
        }
        .help(row.entry.path)
    }

    /// 双击或点展开按钮时切换目录；文件不做处理。
    private func open(_ paths: Set<String>) {
        guard
            paths.count == 1,
            let entry = entries(paths).first, entry.isDirectory,
            session.isConnected
        else { return }

        Task {
            await toggleDirectory(entry)
        }
    }

    /// 按列表顺序取出所选的条目。
    private func entries(_ paths: Set<String>) -> [TreeEntry] {
        tree.rows.map(\.entry).filter { paths.contains($0.path) }
    }

    /// 展开或收起目录并按需经会话加载子条目。
    private func toggleDirectory(_ entry: TreeEntry) async {
        await tree.toggle(entry, location: session.repository) { objectID, directory in
            try await session.treeEntries(ofTree: objectID, in: directory)
        }
    }

    /// 重新读取根目录。
    private func reload() async {
        guard session.isConnected else {
            return
        }

        await tree.reopen(commit, location: session.repository) { objectID, directory in
            try await session.treeEntries(ofTree: objectID, in: directory)
        }
    }
}
