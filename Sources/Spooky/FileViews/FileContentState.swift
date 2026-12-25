import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - FileContentState

/// 某个版本的文件原文、逐行追溯与贡献者；薄 `@Observable` 桥接至无头 ``HeadlessFileContentStateEngine``。
@MainActor
@Observable
final class FileContentState {
    /// 底层无头文件内容状态机。
    @ObservationIgnored
    let core: HeadlessFileContentStateEngine

    /// 当前查看的文件，使用树中存储的形式；没有打开文件时为 nil。
    private(set) var path: String? = nil

    /// 选定版本的完整哈希；nil 表示跟随当前 HEAD。
    private(set) var revision: String? = nil

    /// 显示原文还是逐行追溯。
    var mode = FileContentMode.raw {
        didSet {
            guard !isSyncingFromEngine, mode != oldValue else {
                return
            }

            if let decision = core.setMode(mode) {
                applyLoadDecision(decision)
            }
        }
    }

    /// 已读取的原文。
    private(set) var content: FileRevisionContent? = nil

    /// 逐行追溯的结果，只在 Blame 模式下读取。
    private(set) var blame: FileBlame? = nil

    /// 逐行追溯各行的显示形式，与行号一一对应。
    private(set) var blameLines: [String] = []

    /// 修改过这个文件的作者，读取完成前为 nil。
    private(set) var contributors: [FileContributor]? = nil

    /// 是否正在读取。
    private(set) var isLoading = false

    /// 读取失败的可复制诊断；失败时不显示空文件。
    private(set) var failure: CoreFailure? = nil

    /// 单击注释后一起高亮的提交。
    var highlightedCommit: String? = nil {
        didSet {
            guard !isSyncingFromEngine, highlightedCommit != oldValue else {
                return
            }

            core.setHighlightedCommit(highlightedCommit)
        }
    }

    /// 当前 HEAD；仓库还没有提交时为 nil。
    private(set) var head: String? = nil

    /// 当前仓库的执行器。
    @ObservationIgnored
    private var runner: GitRunner? = nil

    /// 当前的读取任务。
    @ObservationIgnored
    private var task: Task<Void, Never>? = nil

    /// 正在从无头引擎回写镜像字段，抑制 `didSet` 循环同步。
    @ObservationIgnored
    private var isSyncingFromEngine = false

    /// 原文与逐行追溯的读取记进的 Activity 列表，由会话设成它自己的列表。
    @ObservationIgnored
    var activities = RepositoryActivities()

    /// 实际读取的提交：选定的版本或当前 HEAD。
    var resolvedRevision: String? { revision ?? head }

    /// 创建文件内容状态，仓库会话复用引擎句柄持有的文件内容状态机。
    init(core: HeadlessFileContentStateEngine = HeadlessFileContentStateEngine()) {
        self.core = core
    }

    /// 打开一个文件的某个版本。
    ///
    /// - Parameters:
    ///   - revision: 提交的完整哈希；nil 表示跟随当前 HEAD。
    ///   - head: 当前 HEAD，仓库还没有提交时为 nil。
    func open(_ path: String, revision: String?, mode: FileContentMode, head: String?, runner: GitRunner) {
        close()
        self.runner = runner
        self.head = head
        self.revision = revision

        isSyncingFromEngine = true
        self.mode = mode
        isSyncingFromEngine = false
        self.path = path

        let decision = core.open(path, revision: revision, mode: mode, head: head)
        applyLoadDecision(decision)
    }

    /// 版本选择器换到另一个版本；nil 回到跟随 HEAD。
    func select(revision: String?) {
        guard let decision = core.select(revision: revision) else {
            return
        }

        self.revision = revision
        applyLoadDecision(decision)
    }

    /// 文件选择器换到同一版本里的另一个文件。
    func select(path: String) {
        guard let decision = core.select(path: path) else {
            return
        }

        self.path = path
        applyLoadDecision(decision)
    }

    /// 刷新后的 HEAD 变化时，跟随 HEAD 的视图重读。
    ///
    /// - Parameter records: 重读是否记进 Activity，与引起它的刷新相同。
    func update(head: String?, records: Bool = true) {
        guard path != nil, head != self.head else {
            return
        }

        self.head = head

        if let decision = core.update(head: head, records: records) {
            applyLoadDecision(decision)
        }
    }

    /// 读取原文、贡献者，以及 Blame 模式下的逐行追溯。
    ///
    /// - Parameter records: 原文与逐行追溯是否记进 Activity；自动刷新引起的重读不记。
    func load(records: Bool = true) {
        let decision = core.beginLoad(records: records)
        applyLoadDecision(decision)
    }

    /// 关闭视图，清除全部结果。
    func close() {
        task?.cancel()
        task = nil
        core.close()

        path = nil
        revision = nil
        head = nil
        runner = nil
        content = nil
        blame = nil
        blameLines = []
        contributors = nil
        isLoading = false
        failure = nil

        isSyncingFromEngine = true
        highlightedCommit = nil
        isSyncingFromEngine = false
    }
}

// MARK: - Private

extension FileContentState {
    /// 根据无头决策重置镜像属性并按需启动异步读取任务。
    private func applyLoadDecision(_ decision: HeadlessFileContentLoadDecision) {
        task?.cancel()
        task = nil

        failure = nil
        blame = nil
        blameLines = []
        content = nil
        isLoading = false

        isSyncingFromEngine = true
        highlightedCommit = nil
        isSyncingFromEngine = false

        switch decision {
        case .noTarget:
            break

        case .missing(let missing):
            content = missing
            contributors = []

        case .ticket(let ticket):
            guard let runner else {
                return
            }

            isLoading = true

            task = Task { [weak self] in
                await self?.performLoad(ticket: ticket, runner: runner)
            }
        }
    }

    /// 执行原文、贡献者与可选 Blame 读取并写入结果。
    private func performLoad(
        ticket: HeadlessFileContentLoadTicket,
        runner: GitRunner
    ) async {
        let core = core

        do {
            let loadedContent = try await activities.recordRead(
                [.read(.blob)],
                in: runner.location,
                records: ticket.records
            ) {
                try await runner.withHistoryFFI { ffiRunner, token in
                    try await core.executeLoadContent(
                        runner: ffiRunner,
                        ticket: ticket,
                        cancelToken: token
                    )
                }
            }

            // 贡献者与逐行追溯互不依赖，服务器上只占一次往返的等待时间
            async let loadedContributors = runner.withHistoryFFI { ffiRunner, token in
                try await core.executeLoadContributors(
                    runner: ffiRunner,
                    ticket: ticket,
                    resolvedPath: loadedContent.path,
                    cancelToken: token
                )
            }

            var loadedBlame: FileBlame? = nil

            if ticket.mode == .blame, loadedContent.unavailable == nil {
                loadedBlame = try await activities.recordRead(
                    [.read(.blame)],
                    in: runner.location,
                    records: ticket.records
                ) {
                    try await runner.withHistoryFFI { ffiRunner, token in
                        try await core.executeLoadBlame(
                            runner: ffiRunner,
                            ticket: ticket,
                            resolvedPath: loadedContent.path,
                            cancelToken: token
                        )
                    }
                }
            }

            let resolvedContributors = try await loadedContributors

            guard !Task.isCancelled else {
                ticket.cancel()
                _ = core.failLoad(ticket: ticket)
                return
            }

            guard
                let outcome = try core.applyLoaded(
                    ticket: ticket,
                    content: loadedContent,
                    blame: loadedBlame,
                    contributors: resolvedContributors
                )
            else {
                return
            }

            path = outcome.path
            content = outcome.content
            blame = outcome.blame
            blameLines = outcome.blameLines
            contributors = outcome.contributors
            isLoading = false
        } catch {
            if Task.isCancelled {
                ticket.cancel()
            }

            let appliedFailure = core.failLoad(ticket: ticket)

            guard appliedFailure, !Task.isCancelled else {
                return
            }

            failure = CoreFailure(error: error, opening: false, location: runner.location)
            isLoading = false
        }
    }
}
