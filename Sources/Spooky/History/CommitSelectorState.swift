import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - CommitSelectorState

/// 整页提交详情版本选择器的读取状态：薄 `@Observable` 桥接至无头 ``HeadlessCommitSelectorEngine``。
///
/// 过期的读取不能覆盖新的结果；视图只管布局。
@MainActor
@Observable
final class CommitSelectorState {
    /// 第一页与每次续载的条数。
    static let pageSize = HeadlessCommitSelectorEngine.pageSize

    /// 搜索框输入停顿这么久之后才重新读取。
    private static let searchDelay = Duration.milliseconds(300)

    /// 已读到的提交，按历史的默认顺序。
    private(set) var commits: [HistoryCommit] = []

    /// 上一次读到的是满页，滚到最后一行时续载。
    private(set) var hasMore = false

    /// 是否正在读取。
    private(set) var isLoading = false

    /// 读取失败的可复制诊断。
    private(set) var failure: CoreFailure? = nil

    /// 高亮的提交；读完第一页后它不在列表里时改为第一行。
    var highlightedID: String? = nil {
        didSet {
            guard !isSyncingFromEngine else {
                return
            }

            core.setHighlightedID(highlightedID)
        }
    }

    /// 底层无头版本选择器状态机。
    @ObservationIgnored
    private let core = HeadlessCommitSelectorEngine()

    /// 当前仓库的执行器。
    @ObservationIgnored
    private var runner: GitRunner? = nil

    /// 第一页或续载的读取任务。
    @ObservationIgnored
    private var pageTask: Task<Void, Never>? = nil

    /// 搜索框输入的延迟任务。
    @ObservationIgnored
    private var searchTask: Task<Void, Never>? = nil

    /// 正在从引擎同步镜像字段，抑制 `didSet` 回写。
    @ObservationIgnored
    private var isSyncingFromEngine = false

    /// 从 HEAD 开始列出仓库的提交，搜索与高亮都重置。
    func open(runner: GitRunner?, head: String?) {
        close()
        self.runner = runner
        core.open(head: head)
        reload()
    }

    /// 搜索框内容变化，停顿片刻后按提交说明重读第一页。
    func search(_ text: String) {
        searchTask?.cancel()

        searchTask = Task { [weak self] in
            try? await Task.sleep(for: Self.searchDelay)

            // 停顿期间又有输入时，只按最后一次的内容重读。
            guard let self, !Task.isCancelled else {
                return
            }

            searchTask = nil

            guard core.setSearchText(text) else {
                return
            }

            reload()
        }
    }

    /// 按当前搜索内容从第一页重读。
    func reload() {
        pageTask?.cancel()
        pageTask = nil
        core.prepareReload()
        commits = []
        hasMore = false
        failure = nil
        isLoading = false

        loadFirstPage()
    }

    /// 列表显示到最后一行时续载下一页，读到不满一页为止。
    func loadNextPage() {
        guard !isLoading, hasMore, failure == nil, let runner else {
            return
        }

        guard let ticket = core.beginNextPage() else {
            return
        }

        runPageLoad(ticket: ticket, runner: runner)
    }

    /// ↑ ↓ 把高亮移到上一行或下一行，到第一行或最后一行时停住。
    func moveHighlight(by offset: Int) {
        guard let next = core.moveHighlight(by: offset) else {
            return
        }

        withEngineSync {
            highlightedID = next
        }
    }

    /// 弹出框关闭时停止读取并清除全部结果。
    func close() {
        pageTask?.cancel()
        pageTask = nil
        searchTask?.cancel()
        searchTask = nil
        runner = nil
        core.close()
        commits = []
        hasMore = false
        isLoading = false
        failure = nil

        withEngineSync {
            highlightedID = nil
        }
    }
}

// MARK: - Private

extension CommitSelectorState {
    /// 同步申请第 0 页票据并启动读取任务。
    private func loadFirstPage() {
        guard let runner else {
            return
        }

        let ticket = core.beginFirstPage()
        runPageLoad(ticket: ticket, runner: runner)
    }

    /// 执行给定分页票据并按代次应用结果或错误。
    private func runPageLoad(ticket: HeadlessCommitSelectorTicket, runner: GitRunner) {
        isLoading = true

        pageTask = Task { [weak self] in
            await self?.performPageLoad(ticket: ticket, runner: runner)
        }
    }

    /// 写入读到的一页并同步高亮状态。
    private func apply(_ outcome: HeadlessCommitSelectorPageOutcome) {
        if outcome.replacesExisting {
            commits = outcome.commits
        } else {
            commits += outcome.commits
        }

        hasMore = outcome.hasMore

        withEngineSync {
            highlightedID = outcome.highlightedID
        }
    }

    /// 在抑制 `didSet` 回写的上下文中更新高亮镜像属性。
    private func withEngineSync(_ action: () -> Void) {
        isSyncingFromEngine = true
        defer { isSyncingFromEngine = false }
        action()
    }

    /// 异步执行分页读取并按代次提交至引擎与状态属性。
    private func performPageLoad(ticket: HeadlessCommitSelectorTicket, runner: GitRunner) async {
        let core = core

        do {
            let prepared = try await runner.withHistoryFFI { ffiRunner, token in
                try await core.preparePageRead(
                    runner: ffiRunner,
                    ticket: ticket,
                    cancelToken: token
                )
            }

            guard !Task.isCancelled else {
                _ = core.failPageRead(ticket: ticket)
                return
            }

            let outcome = core.commitPageRead(
                ticket: ticket,
                prepared: prepared,
                cancelled: false
            )

            guard outcome.applied else {
                return
            }

            apply(outcome)
            isLoading = core.snapshot.isLoading
        } catch {
            let stillCurrent = core.failPageRead(ticket: ticket)

            guard !Task.isCancelled else {
                return
            }

            let snapshot = core.snapshot
            isLoading = snapshot.isLoading

            if stillCurrent, !snapshot.isLoading {
                failure = CoreFailure(error: error, opening: false, location: runner.location)
            }
        }
    }
}
