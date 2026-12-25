import Foundation
import SpookyMacAdapters
import SpookyServices

// MARK: - HistoryBaseComparison

/// 历史里所选分支与一个基准分支的比较：分叉点、双向提交数与合并预览。
struct HistoryBaseComparison: Equatable {
    /// 所选的本地分支。
    let branch: RepositoryReference

    /// 基准分支。
    let base: RepositoryReference

    /// 两者的分叉点；还在读取或没有共同历史时为 nil。
    var forkPoint: String? = nil

    /// 双向提交数与合并预览；还在读取时为 nil。
    var comparison: BranchComparison? = nil

    /// 分支没有自己的提交：顶端就是分叉点。
    var hasNoNewCommits: Bool { forkPoint == branch.objectID }

    /// 并入时冲突的文件；没有冲突或还在读取时为空。
    var conflicts: [String] {
        guard case .conflicts(let paths) = comparison?.merge else {
            return []
        }

        return paths
    }

    /// 基准有新提交、且并入分支时没有冲突。
    var integratesCleanly: Bool {
        guard let comparison, comparison.divergence.behind > 0 else {
            return false
        }

        switch comparison.merge {
        case .clean, .unchanged:
            return true

        case .conflicts, .unavailable:
            return false
        }
    }

    /// 直接创建比较模型。
    init(
        branch: RepositoryReference,
        base: RepositoryReference,
        forkPoint: String? = nil,
        comparison: BranchComparison? = nil
    ) {
        self.branch = branch
        self.base = base
        self.forkPoint = forkPoint
        self.comparison = comparison
    }

    /// 从无头比较模型转换。
    init(headless: HeadlessHistoryBaseComparison) {
        branch = headless.branch
        base = headless.base
        forkPoint = headless.forkPoint
        comparison = headless.comparison.map { item in
            let merge: MergePreview =
                switch item.merge {
                case .unchanged: .unchanged
                case .clean: .clean
                case .conflicts(let paths): .conflicts(paths)
                case .unavailable(let message): .unavailable(message)
                }

            return BranchComparison(divergence: item.divergence, merge: merge)
        }
    }
}

// MARK: - Compare Branches

extension RepositoryHistoryState {
    /// 是否打开了 Compare Branches。
    var comparesBranches: Bool {
        core.comparesBranches
    }

    /// 单选的本地分支；多选、全部历史或分离 HEAD 时为 nil。
    var selectedLocalBranch: RepositoryReference? {
        core.selectedLocalBranch
    }

    /// 所选分支的默认基准：父分支仍存在时用它，否则依次取标准名的基准分支与引用名排第一的其它本地分支。
    func defaultBase(for branch: RepositoryReference) -> RepositoryReference? {
        core.defaultBase(for: branch)
    }

    /// 选择 Compare to 的基准分支后重新比较。
    func selectComparisonBase(_ id: String) {
        comparisonTask?.cancel()
        comparisonTask = nil
        comparisonBase = id

        let ticket = core.selectComparisonBase(id)
        syncComparisonHeadersFromEngine()

        if let ticket {
            runComparisonTask(ticket: ticket)
        }
    }

    /// 读取所选分支与基准、父分支的比较；搜索时不比较，比较结果到达后重排表格行。
    func loadBaseComparison() {
        comparisonTask?.cancel()
        comparisonTask = nil

        let ticket = core.prepareBaseComparison()
        syncComparisonHeadersFromEngine()

        if let ticket {
            runComparisonTask(ticket: ticket)
        }
    }

    /// 从无头状态机同步当前基准与父分支比较头部，并重排表格行。
    func syncComparisonHeadersFromEngine() {
        baseComparison = core.baseComparison.map(HistoryBaseComparison.init(headless:))
        parentComparison = core.parentComparison.map(HistoryBaseComparison.init(headless:))
        updateComparisonRows()
    }

    /// 按日期分组排好表格行，再插入分叉点行或 “没有新提交” 行。
    func updateComparisonRows() {
        updateParentCommits()

        let base = HistoryRow.rows(for: commits, grouping: grouping)

        guard let comparison = baseComparison, let fork = comparison.forkPoint else {
            rows = base
            return
        }

        // 基准正是所选分支的父分支时，两种行都按父分支说明；手动选了别的分支或默认取了其它基准时只写分支名
        let isParent = snapshot?.metadata(for: comparison.branch.id).parent == comparison.base.id

        if comparison.hasNoNewCommits {
            rows = [.noNewCommits(comparison.base.name, isParent: isParent)] + base
            return
        }

        guard let index = base.firstIndex(where: { $0.commit?.id == fork }) else {
            rows = base
            return
        }

        var result = base
        result.insert(.forkPoint(comparison.base.name, isParent: isParent), at: index)
        rows = result
    }

    /// 启动异步分叉点与双向比较任务，并在完成后同步置灰提交标记。
    func runComparisonTask(ticket: HeadlessHistoryComparisonTicket) {
        guard let runner else {
            return
        }

        let core = core

        comparisonTask = Task { [weak self] in
            let prepared = try? await runner.withHistoryFFI { ffiRunner, token in
                await core.prepareComparisonRead(
                    runner: ffiRunner,
                    ticket: ticket,
                    cancelToken: token
                )
            }

            guard let self else {
                return
            }

            guard !Task.isCancelled, let prepared else {
                core.failComparisonRead(ticket: ticket)
                return
            }

            let outcome = core.commitComparisonRead(
                ticket: ticket,
                prepared: prepared,
                cancelled: false
            )

            guard outcome.applied else {
                return
            }

            baseComparison = outcome.baseComparison.map(HistoryBaseComparison.init(headless:))
            parentComparison = outcome.parentComparison.map(HistoryBaseComparison.init(headless:))
            comparisonTask = nil
            updateComparisonRows()
        }
    }

    /// 从 Rust 位标记数组的 bit 2 同步分叉点及其祖先集合，置灰显示。
    private func updateParentCommits() {
        guard baseComparison?.forkPoint != nil else {
            if !parentCommits.isEmpty {
                parentCommits = []
            }

            return
        }

        let flags = core.commitFlags()
        var marked = Set<String>()

        flags.withUnsafeBytes { buffer in
            for (index, commit) in commits.enumerated() where index < buffer.count {
                if (buffer[index] & 4) != 0 {
                    marked.insert(commit.id)
                }
            }
        }

        if marked != parentCommits {
            parentCommits = marked
        }
    }
}
