import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - RepositoryReflogState

/// Reflog 视图的状态：薄 `@Observable` 桥接至无头 ``HeadlessReflogStateEngine`` 与复用的右栏提交详情。
@MainActor
@Observable
final class RepositoryReflogState {
    /// 底层无头引用日志状态机。
    @ObservationIgnored
    let core: HeadlessReflogStateEngine

    /// 右栏的提交详情，与历史视图的详情共用同一套视图。
    let detail: RepositoryHistoryState

    /// 正在从引擎同步镜像属性，抑制 `didSet` 循环写回。
    @ObservationIgnored
    private var isSyncingFromEngine = false

    /// 所看的引用：`HEAD` 或本地分支的完整引用名。
    private(set) var reference = "HEAD"

    /// 已读到的记录，从新到旧。
    private(set) var entries: [ReflogEntry] = []

    /// 是否还有下一页。
    private(set) var hasMore = false

    /// 正在读取一页。
    private(set) var isLoading = false

    /// 第一页是否已经读到，区分读取中与没有记录。
    private(set) var isLoaded = false

    /// 读取失败的可复制诊断。
    private(set) var failure: CoreFailure? = nil

    /// 选中的记录在查询结果中的位置。
    var selectedID: Int? = nil {
        didSet {
            guard !isSyncingFromEngine, selectedID != oldValue else { return }

            let (_, commit) = core.setSelectedID(selectedID)

            if let runner {
                detail.show(commit, runner: runner)
            }
        }
    }

    /// 正在生效的搜索文字。
    private(set) var query = ""

    /// 当前仓库的执行器；没有打开仓库时为 nil。
    private var runner: GitRunner? = nil

    /// 当前仓库的位置，换仓库时据此清空。
    private var location: RepositoryLocation? = nil

    /// 读取一页的任务。
    private var pageTask: Task<Void, Never>? = nil

    /// 选中的记录；没有选中或它已不在列表里时为 nil。
    var selectedEntry: ReflogEntry? {
        entries.first { $0.id == selectedID }
    }

    /// 正在运行的读取任务，退出前等待它们结束。
    var activeTasks: [Task<Void, Never>] {
        [pageTask].compactMap { $0 } + detail.activeTasks
    }

    /// 创建引用日志状态桥接；会话场景注入句柄共享的无头引用日志状态机。
    init(core: HeadlessReflogStateEngine = HeadlessReflogStateEngine()) {
        self.core = core
        detail = RepositoryHistoryState(core: core.detail)
    }

    /// 打开仓库的 Reflog：换了仓库时先清空并回到 HEAD，再读第一页。
    func load(runner: GitRunner, location: RepositoryLocation) {
        if self.location != location {
            resetLocalMirror()
            detail.close()
            self.location = location
        }

        self.runner = runner
        let ticket = core.openOrReload(location: location)
        runPageTask(ticket: ticket, runner: runner)
    }

    /// 换看另一个引用的记录，从第一页重新读取；上一个引用的记录先撤下，第一页读出之前列表显示读取中。
    func show(reference: String) {
        guard let ticket = core.showReference(reference) else { return }

        pageTask?.cancel()
        pageTask = nil
        self.reference = reference
        entries = []
        hasMore = false
        isLoaded = false
        failure = nil
        withEngineSync { selectedID = nil }

        if let runner {
            runPageTask(ticket: ticket, runner: runner)
        }
    }

    /// 搜索框的文字变化后按说明重新读取第一页。
    func search(_ text: String) {
        guard let ticket = core.search(text) else { return }

        query = text.trimmingCharacters(in: .whitespacesAndNewlines)

        if let runner {
            runPageTask(ticket: ticket, runner: runner)
        }
    }

    /// 按同一引用与搜索条件重读：至少读回已加载的条数，原来选中的记录在后续页里时也能找回。
    func reload() {
        guard let runner else { return }

        let ticket = core.reload()
        runPageTask(ticket: ticket, runner: runner)
    }

    /// 滚到列表底部时续读下一页。
    func loadNextPage() {
        guard let runner, let ticket = core.loadNextPage() else { return }

        runPageTask(ticket: ticket, runner: runner)
    }

    /// 关闭仓库时清空记录、选择与详情，回到 HEAD。
    func close() {
        pageTask?.cancel()
        pageTask = nil
        core.close()
        detail.close()
        runner = nil
        location = nil
        resetLocalMirror()
    }
}

// MARK: - Private

extension RepositoryReflogState {
    /// 执行分页票据并在 104 字节紧凑缓冲结果回到主线程后更新镜像与详情。
    private func runPageTask(ticket: HeadlessReflogPageTicket, runner: GitRunner) {
        pageTask?.cancel()
        isLoading = true
        failure = nil

        pageTask = Task { [weak self] in
            await self?.performPageTask(ticket: ticket, runner: runner)
        }
    }

    /// 异步执行单轮引用日志分页读取并在主线程提交结果。
    private func performPageTask(ticket: HeadlessReflogPageTicket, runner: GitRunner) async {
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
                _ = core.failPageRead(ticket: ticket, cancelled: true)
                return
            }

            let outcome = core.commitPageRead(
                ticket: ticket,
                prepared: prepared,
                cancelled: false
            )

            guard outcome.applied else { return }

            applyPageOutcome(outcome, runner: runner)
        } catch {
            let cancelled = Task.isCancelled
                || error is CancellationError
                || ((error as? GitError)?.isCancelled ?? false)

            let stillValid = core.failPageRead(ticket: ticket, cancelled: cancelled)

            guard stillValid, core.isGenerationCurrent(ticket.generation), !cancelled else {
                return
            }

            failure = CoreFailure(error: error, opening: false, location: location)
            isLoaded = true
        }

        guard core.isGenerationCurrent(ticket.generation) else { return }

        isLoading = false
    }

    /// 应用重读或分页增量结果，并在重读后刷新右栏详情。
    private func applyPageOutcome(_ outcome: HeadlessReflogPageOutcome, runner: GitRunner) {
        if outcome.isReload {
            entries = outcome.entries
            hasMore = outcome.hasMore
            isLoaded = true

            withEngineSync {
                selectedID = outcome.selectedID
            }

            if outcome.shouldRefreshDetail {
                detail.show(outcome.selectedCommit, runner: runner)
            }
        } else {
            entries += outcome.entries
            hasMore = outcome.hasMore
        }
    }

    /// 重置本地镜像属性。
    private func resetLocalMirror() {
        entries = []
        hasMore = false
        isLoading = false
        isLoaded = false
        failure = nil
        query = ""
        reference = "HEAD"
        withEngineSync { selectedID = nil }
    }

    /// 在抑制 `didSet` 回写的上下文中同步引擎状态。
    private func withEngineSync(_ action: () -> Void) {
        isSyncingFromEngine = true
        defer { isSyncingFromEngine = false }
        action()
    }
}
