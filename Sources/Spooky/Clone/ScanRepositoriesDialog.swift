import SpookyMacAdapters
import SwiftUI

// MARK: - ScanRepositoriesDialog

/// 在选定的目录里寻找仓库并加入书签：本机或一台服务器上的目录，只扫描用户选的这个目录。
///
/// 服务器只在 B 上扫描，结果边找边显示，按主机分组；已有书签的仓库不列出。可以多次扫描不同的机器，结果累加。
struct ScanRepositoriesDialog: View {
    /// 浏览与扫描所选机器的目录。
    let hostEngine: HostEngine

    /// 已有书签的仓库，不再列出。
    let existing: Set<RepositoryLocation>

    /// 关闭对话框。
    let close: () -> Void

    /// 把勾选的仓库加入书签。
    let add: ([RepositoryLocation]) -> Void

    /// 要扫描的目标机器与目录选择状态。
    @State
    private var directoryChoice: HostDirectoryChoice

    /// 找到的仓库，按找到的顺序。
    @State
    private var results: [RepositoryLocation] = []

    /// 勾选的仓库。
    @State
    private var selected: Set<RepositoryLocation> = []

    /// 结果表表头选的排序，没点过表头时为空。
    @State
    private var sortOrder: [KeyPathComparator<ScanResult>] = []

    /// 正在进行的扫描。
    @State
    private var scan: Task<Void, Never>? = nil

    /// 扫描失败的说明与原文。
    @State
    private var failure: AppFailure? = nil

    /// 目录、结果列表与状态行。
    var body: some View {
        DialogLayout(
            title: AppLocalization.text("scan.title"),
            message: AppLocalization.text("scan.message"),
            submitTitle: AppLocalization.text("scan.add"),
            error: nil,
            canSubmit: !selected.isEmpty,
            cancel: {
                scan?.cancel()
                directoryChoice.cancelTasks()
                close()
            },
            submit: {
                scan?.cancel()
                directoryChoice.cancelTasks()
                close()
                add(results.filter(selected.contains))
            }
        ) {
            VStack(alignment: .leading, spacing: 8) {
                DialogForm {
                    HostDirectoryRows.rows(label: AppLocalization.text("scan.in"), choice: directoryChoice)

                    DialogFormRow(label: "") {
                        Button(AppLocalization.text(scan == nil ? "scan.start" : "scan.stop"), action: toggleScan)
                            .disabled(scan == nil && !directoryChoice.directory.path.hasPrefix("/"))
                    }
                }

                resultList

                if let failure {
                    FailureDetailsView(failure: failure)
                        .padding(.horizontal, 20)
                }

                statusRow
            }
        }
        .sheet(isPresented: $directoryChoice.isBrowsing) {
            if let host = directoryChoice.directory.host {
                ServerDirectoryBrowser(
                    host: host,
                    path: directoryChoice.directory.path,
                    hosts: hostEngine
                ) { chosen in
                    directoryChoice.isBrowsing = false

                    if let chosen {
                        directoryChoice.setRemotePath(chosen)
                    }
                }
            }
        }
        .onDisappear {
            scan?.cancel()
            directoryChoice.cancelTasks()
        }
    }

    /// 创建扫描仓库对话框。
    ///
    /// - Parameters:
    ///   - hosts: 菜单里列出的服务器主机别名。
    ///   - hostEngine: 浏览与扫描所选机器目录的主机服务。
    ///   - existing: 已有书签的仓库集合，结果中不再列出。
    ///   - close: 关闭对话框。
    ///   - add: 把勾选的仓库加入书签。
    init(
        hosts: [String],
        hostEngine: HostEngine,
        existing: Set<RepositoryLocation>,
        close: @escaping () -> Void,
        add: @escaping ([RepositoryLocation]) -> Void
    ) {
        self.hostEngine = hostEngine
        self.existing = existing
        self.close = close
        self.add = add

        _directoryChoice = State(
            initialValue: HostDirectoryChoice(
                directory: .local(path: NSHomeDirectory()),
                localDefaultPath: NSHomeDirectory(),
                hosts: hosts,
                hostEngine: hostEngine
            )
        )
    }
}

// MARK: - Layout

extension ScanRepositoriesDialog {
    /// 按主机分组的结果表：勾选列与 Name 列，两列都能点表头排序，只在每台主机的分组内排。
    private var resultList: some View {
        Table(of: ScanResult.self, sortOrder: $sortOrder) {
            TableColumn("", value: \.selectionRank) { result in
                Toggle("", isOn: binding(for: result.location))
                    .toggleStyle(.checkbox)
                    .labelsHidden()
            }
            .width(28)

            TableColumn(
                AppLocalization.text("scan.column.name"),
                value: \.name,
                comparator: .localizedStandard
            ) { result in
                VStack(alignment: .leading, spacing: 2) {
                    Text(result.name)
                        .font(.system(size: 13))

                    Text(result.location.path)
                        .font(.system(size: 11))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                }
            }
        } rows: {
            let groups = Self.groups(
                of: results,
                selected: selected,
                sortOrder: sortOrder
            )

            ForEach(groups, id: \.title) { group in
                Section(group.title) {
                    ForEach(group.rows) { TableRow($0) }
                }
            }
        }
        .frame(height: 200)
        .padding(.horizontal, 20)
    }

    /// 全选、扫描中的转圈与找到的数量。
    private var statusRow: some View {
        HStack(spacing: 8) {
            Button(AppLocalization.text("scan.selectAll")) { selected = Set(results) }
                .controlSize(.small)
                .disabled(results.isEmpty)

            if scan != nil {
                ProgressView()
                    .controlSize(.small)

                Text(AppLocalization.text("scan.searching"))
            } else if !results.isEmpty {
                Text(AppLocalization.text("scan.found", results.count))
            }
        }
        .font(.system(size: 11))
        .foregroundStyle(.secondary)
        .padding(.horizontal, 20)
        .padding(.bottom, 12)
    }

    /// 结果按机器分组：本机在前，服务器按主机别名排序；组内按表头选的排序，没选过时保持找到的顺序。
    static func groups(
        of results: [RepositoryLocation],
        selected: Set<RepositoryLocation>,
        sortOrder: [KeyPathComparator<ScanResult>]
    ) -> [(title: String, rows: [ScanResult])] {
        let grouped = Dictionary(grouping: results) { $0.host ?? "" }

        return grouped.keys.sorted().map { host in
            let title = host.isEmpty ? AppLocalization.text("clone.machine.local") : host

            let rows = (grouped[host] ?? []).map {
                ScanResult(location: $0, isSelected: selected.contains($0))
            }

            return (title, sortOrder.isEmpty ? rows : rows.sorted(using: sortOrder))
        }
    }
}

// MARK: - ScanResult

/// 扫描结果表的一行：找到的仓库与它的勾选状态。
struct ScanResult: Identifiable {
    /// 找到的仓库。
    let location: RepositoryLocation

    /// 是否勾选。
    let isSelected: Bool

    /// 以仓库位置区分各行。
    var id: RepositoryLocation { location }

    /// 仓库名，Name 列按它排序。
    var name: String { location.name }

    /// 勾选列的排序值：勾选的为 0，没勾选的为 1。
    var selectionRank: Int { isSelected ? 0 : 1 }
}

// MARK: - Private

extension ScanRepositoriesDialog {
    /// 一个结果的勾选状态。
    private func binding(for location: RepositoryLocation) -> Binding<Bool> {
        Binding(
            get: { selected.contains(location) },
            set: { isOn in
                if isOn {
                    selected.insert(location)
                } else {
                    selected.remove(location)
                }
            }
        )
    }

    /// 开始扫描选定的目录，或停止正在进行的扫描；找到的仓库默认勾选。
    private func toggleScan() {
        if let scan {
            scan.cancel()
            self.scan = nil
            return
        }

        DialogAnimation.perform { failure = nil }
        let target = directoryChoice.directory

        scan = Task {
            // 服务器的主机连接先装上询问凭据与口令的处理器
            do {
                for try await location in await hostEngine.repositories(in: target)
                    where !existing.contains(location) && !results.contains(location)
                {
                    results.append(location)
                    selected.insert(location)
                }
            } catch {
                DialogAnimation.perform { failure = AppFailure(error: error, opening: false, location: target) }
            }

            scan = nil
        }
    }
}
