import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters

// MARK: - RevisionComparisonState

/// 两个版本比较的读取状态：目标独有的提交分页，以及从基准到目标的改动与按需读取的补丁。
///
/// 与界面解耦，历史详情与分支整理的详情都可以持有一份。
@MainActor
@Observable
final class RevisionComparisonState {
    /// 比较的一侧：完整哈希与用户看到的名字。
    struct Side: Equatable {
        /// 提交的完整哈希。
        let id: String

        /// 引用名或短哈希。
        let title: String
    }

    /// 自动展开阈值与运行配置的持久化端口，测试可注入内存实现或临时偏好域。
    @ObservationIgnored
    var persistence: any PersistencePort = UserDefaultsPersistence()

    /// 比较的基准。
    private(set) var base: Side? = nil

    /// 比较的目标。
    private(set) var target: Side? = nil

    /// 显示改动；否则显示提交。
    var showsChangeset = false

    /// 已加载的目标独有提交。
    private(set) var commits: [HistoryCommit] = []

    /// 最近一次未按条件过滤时加载的目标独有提交，搜索提交期间保持稳定。
    private(set) var unfilteredCommits: [HistoryCommit] = []

    /// 还有下一页提交。
    private(set) var hasMoreCommits = false

    /// 正在读取提交。
    private(set) var isLoadingCommits = false

    /// 从基准到目标改动的文件。
    private(set) var changes: [CommitFileChange] = []

    /// 正在读取改动。
    private(set) var isLoadingChanges = false

    /// 提交或改动的读取失败。
    private(set) var failure: CoreFailure? = nil

    /// 展开的文件。
    var expandedPaths = Set<String>()

    /// 变更文件行的选区，与展开状态分开；换一组版本或结束比较时清空。
    var fileSelection = ChangesetFileSelection()

    /// 提交列表的选区；换一组版本或结束比较时清空。
    var selectedCommitIDs = Set<String>()

    /// 提交搜索条件，按界面中的顺序；工具栏搜索框对应第一个文字条件。
    var searchConditions: [HistorySearchCondition] = []

    /// 工具栏搜索框的范围菜单所选的提交搜索种类。
    var searchScope = HistorySearchCondition.Kind.message

    /// 当前提交列表使用的查询。
    var query = HistoryQuery()

    /// 当前变更文件搜索的范围；为 nil 时工具栏搜索提交。
    var fileSearchKind: HistoryFileSearchKind? = nil

    /// 当前变更文件搜索文本。
    var fileSearchText = ""

    /// 仅当前可见变更集的每个文件都展开时成立，忽略被筛选隐藏的其它身份。
    var allItemsExpanded: Bool {
        let files = filteredChanges
        return !files.isEmpty && files.allSatisfy { expandedPaths.contains($0.path) }
    }

    /// 已读取的文件补丁。
    private(set) var diffs: [String: CommitDiff] = [:]

    /// 单个文件的读取失败。
    private(set) var diffFailures: [String: CoreFailure] = [:]

    /// 当前仓库的执行器。
    @ObservationIgnored
    private(set) var runner: GitRunner? = nil

    /// 改动与补丁的读取任务，关闭比较时取消。
    @ObservationIgnored
    private var tasks: [Task<Void, Never>] = []

    /// 提交搜索条件变化后的延迟重读，输入期间合并为一次。
    @ObservationIgnored
    var searchTask: Task<Void, Never>? = nil

    /// 提交分页的读取任务，仅在重载提交或关闭比较时取消。
    @ObservationIgnored
    var commitTasks: [Task<Void, Never>] = []

    /// 搜索重载提交时递增，丢弃旧提交请求结果而不影响已读取的变更集与补丁。
    @ObservationIgnored
    var commitsGeneration = 0

    /// 比较范围内的贡献者补全读取任务。
    @ObservationIgnored
    var contributorsTask: Task<RepositoryContributors, Error>? = nil

    /// 关闭或换一组版本时递增，丢弃迟到的结果。
    @ObservationIgnored
    var generation = 0

    /// 补丁选项改变时递增，丢弃按旧选项读取的补丁。
    @ObservationIgnored
    private var diffGeneration = 0

    /// 正在比较两个版本。
    var isActive: Bool { base != nil && target != nil }

    /// 比较两个已解析的提交，读取第一页提交与全部改动。
    func open(base: Side, target: Side, runner: GitRunner) {
        close()
        self.base = base
        self.target = target
        self.runner = runner
        loadCommits()
        loadChanges()
    }

    /// 结束比较并取消全部读取，重置全部搜索状态与未过滤提交缓存。
    func close() {
        generation += 1
        commitsGeneration += 1

        for task in tasks {
            task.cancel()
        }

        tasks = []

        for task in commitTasks {
            task.cancel()
        }

        commitTasks = []
        searchTask?.cancel()
        searchTask = nil
        contributorsTask?.cancel()
        contributorsTask = nil

        base = nil
        target = nil
        runner = nil
        commits = []
        unfilteredCommits = []
        hasMoreCommits = false
        isLoadingCommits = false
        changes = []
        isLoadingChanges = false
        failure = nil
        expandedPaths = []
        fileSelection = ChangesetFileSelection()
        selectedCommitIDs = []
        diffs = [:]
        diffFailures = [:]
        searchConditions = []
        searchScope = .message
        query = HistoryQuery()
        fileSearchKind = nil
        fileSearchText = ""
    }

    /// 列表滚到底时读取下一页提交。
    func loadCommits() {
        guard !isLoadingCommits, let comparison else {
            return
        }

        let request = generation
        let commitRequest = commitsGeneration
        let offset = commits.count
        let activeQuery = query
        isLoadingCommits = true

        let task = Task { @MainActor [weak self] in
            do {
                let page = try await comparison.commits(offset: offset, query: activeQuery)

                guard
                    let self,
                    generation == request,
                    commitsGeneration == commitRequest,
                    !Task.isCancelled
                else {
                    return
                }

                commits += page.commits
                hasMoreCommits = page.hasMore

                if !activeQuery.isSearching {
                    unfilteredCommits = commits
                }
            } catch {
                self?.reportCommit(error, request: request, commitRequest: commitRequest)
            }

            guard
                let self,
                generation == request,
                commitsGeneration == commitRequest
            else {
                return
            }

            isLoadingCommits = false
        }

        commitTasks.append(task)
    }

    /// 展开文件时才读取它的补丁；放行大 Diff 只影响这个文件。
    func loadDiff(_ path: String, showLarge: Bool = false) {
        guard
            showLarge || diffs[path] == nil,
            let comparison,
            let file = changes.first(where: { $0.path == path })
        else { return }

        let request = (generation, diffGeneration)
        let settings = EngineSettings.load(from: persistence)
        let options = settings.diffOptions
        let threshold = settings.diffWarningKilobytes
        diffFailures[path] = nil

        track { [weak self] in
            do {
                let diff = try await comparison.diff(
                    of: file,
                    options: options,
                    warningKilobytes: threshold,
                    showLarge: showLarge
                )

                guard let self, (generation, diffGeneration) == request else {
                    return
                }

                diffs[path] = diff
            } catch {
                guard let self, (generation, diffGeneration) == request, !Task.isCancelled else {
                    return
                }

                diffFailures[path] = CoreFailure(error: error, opening: false, location: runner?.location)
            }
        }
    }
}

// MARK: - Actions

extension RevisionComparisonState {
    /// 当前两侧对应的比较服务。
    var comparison: RevisionComparison? {
        guard let runner, let base, let target else {
            return nil
        }

        return RevisionComparison(runner: runner, base: base.id, target: target.id)
    }

    /// 上下文行数或忽略空白改变后丢弃已读的补丁，重新读取展开的文件。
    func reloadDiffs() {
        diffGeneration += 1
        diffs = [:]
        diffFailures = [:]

        for path in expandedPaths {
            loadDiff(path)
        }
    }

    /// 全部展开时逐个读取可见文件补丁，全部收起不丢弃已读的补丁；文件搜索生效时仅操作当前可见文件。
    func expandAll(_ expanded: Bool) {
        let files = filteredChanges
        let paths = Set(files.map(\.path))

        if hasActiveFileSearch {
            expandedPaths = expanded ? expandedPaths.union(paths) : expandedPaths.subtracting(paths)
        } else {
            expandedPaths = expanded ? paths : []
        }

        if expanded {
            for file in files {
                loadDiff(file.path)
            }
        }
    }

    /// 一个文件的纯值补丁描述符，不含平台视图类型。
    func diffDescriptor(path: String) -> CommitFileDiffDescriptor? {
        guard
            let base, let target,
            let file = changes.first(where: { $0.path == path })
        else { return nil }

        return CommitFileDiffDescriptor(commit: target.id, file: file, base: base.id)
    }

    /// 取消进行中的提交分页并清空提交列表状态，供搜索重载前复位。
    func resetCommitsForReload() {
        commitsGeneration += 1

        for task in commitTasks {
            task.cancel()
        }

        commitTasks = []
        commits = []
        hasMoreCommits = false
        isLoadingCommits = false
        failure = nil
    }
}

// MARK: - Private

extension RevisionComparisonState {
    /// 读取全部改动；文件数不超过自动展开阈值时全部展开。
    private func loadChanges() {
        guard let comparison else {
            return
        }

        let request = generation
        isLoadingChanges = true

        track { [weak self] in
            do {
                let files = try await comparison.changes()

                guard let self, generation == request else {
                    return
                }

                changes = files

                let threshold = persistence.integer(forKey: "historyAutoExpand") ?? 0

                if threshold > 0, files.count <= threshold {
                    expandAll(true)
                }
            } catch {
                self?.report(error, request: request)
            }

            guard let self, generation == request else {
                return
            }

            isLoadingChanges = false
        }
    }

    /// 登记改动与补丁读取任务，关闭比较时一起取消。
    private func track(_ operation: @escaping @MainActor () async -> Void) {
        tasks.append(Task { await operation() })
    }

    /// 提交分页读取失败保留可复制的诊断；被取消或已过期的请求不报告。
    private func reportCommit(_ error: Error, request: Int, commitRequest: Int) {
        guard generation == request, commitsGeneration == commitRequest, !Task.isCancelled else {
            return
        }

        failure = CoreFailure(error: error, opening: false, location: runner?.location)
    }

    /// 改动读取失败保留可复制的诊断；被取消或已过期的请求不报告。
    private func report(_ error: Error, request: Int) {
        guard generation == request, !Task.isCancelled else {
            return
        }

        failure = CoreFailure(error: error, opening: false, location: runner?.location)
    }
}
