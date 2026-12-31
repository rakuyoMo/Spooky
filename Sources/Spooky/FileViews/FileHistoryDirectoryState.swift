import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - FileHistoryDirectoryState

/// 一次目录历史详情的逐文件读取状态：薄 `@Observable` 桥接至无头 ``HeadlessFileHistoryDirectoryEngine``。
@MainActor
@Observable
final class FileHistoryDirectoryState {
    /// 底层无头目录文件历史状态机。
    @ObservationIgnored
    let core: HeadlessFileHistoryDirectoryEngine

    /// 换提交或关闭时改变，隔离旧视图的可见性回调。
    private(set) var identity: UUID

    /// 当前提交，目录变更固定与第一父提交比较。
    private(set) var commit: HistoryCommit? = nil

    /// 按 Git 顺序保留的新旧路径和状态。
    private(set) var files: [CommitFileChange] = []

    /// 展开的文件；打开一个提交时全部展开。
    var expandedPaths = Set<String>() {
        didSet {
            guard !isSyncingFromEngine else {
                return
            }

            core.setExpandedPaths(expandedPaths)
        }
    }

    /// 文件行的选区，与展开状态分开；换提交或关闭时清空。
    var fileSelection = ChangesetFileSelection()

    /// 每个真实文件的补丁。
    private(set) var diffs: [String: CommitDiff] = [:]

    /// 每个真实文件的对象能力。
    private(set) var targets: [String: FileHistoryTarget] = [:]

    /// 失败只替换对应文件的内容。
    private(set) var failures: [String: CoreFailure] = [:]

    /// 每文件当前读取的身份，同时用于重建语法着色和图片任务。
    private(set) var requests: [String: UUID] = [:]

    /// 正在读取的文件。
    private(set) var loadingPaths: Set<String> = []

    /// 本次详情所属的执行器。
    @ObservationIgnored
    private var runner: GitRunner? = nil

    /// 会话所属的 Activity 存储。
    @ObservationIgnored
    private var activities = RepositoryActivities()

    /// 逐文件任务，替换时必须先取消旧任务。
    @ObservationIgnored
    private var tasks: [String: Task<Void, Never>] = [:]

    /// 每次读取取当前阈值，测试可提供隔离的配置来源。
    @ObservationIgnored
    private let warningKilobytes: (() -> Int)?

    /// 正在从无头引擎回写镜像字段，抑制 `didSet` 循环同步。
    @ObservationIgnored
    private var isSyncingFromEngine = false

    /// 上下文与空白选项的持久化来源，每次读取重新取值。
    @ObservationIgnored
    var persistence: any PersistencePort {
        didSet {
            core.setPersistence(persistence)
        }
    }

    /// 创建目录状态，阈值与工作区使用同一运行配置。
    init(
        core: HeadlessFileHistoryDirectoryEngine? = nil,
        persistence: any PersistencePort = UserDefaultsPersistence(),
        warningKilobytes: (() -> Int)? = nil
    ) {
        let resolvedCore = core ?? HeadlessFileHistoryDirectoryEngine(
            persistence: persistence,
            warningKilobytesOverride: warningKilobytes?()
        )
        self.core = resolvedCore
        self.persistence = persistence
        self.warningKilobytes = warningKilobytes
        identity = resolvedCore.identity
        resolvedCore.setPersistence(persistence)
    }

    /// 接收已经核实的目录列表，不在视图里另建长期状态。
    func open(
        commit: HistoryCommit,
        files: [CommitFileChange],
        runner: GitRunner,
        activities: RepositoryActivities,
        records: Bool
    ) {
        cancelSwiftTasks()
        self.runner = runner
        self.activities = activities
        fileSelection = ChangesetFileSelection()

        _ = core.open(commit: commit, files: files, records: records)
        syncFullFromEngine()
    }

    /// 无头核心已打开新目录变更集时，同步绑定执行器与镜像状态。
    func syncFromEngineOpen(runner: GitRunner, activities: RepositoryActivities) {
        cancelSwiftTasks()
        self.runner = runner
        self.activities = activities
        fileSelection = ChangesetFileSelection()
        syncFullFromEngine()
    }

    /// 无头核心已关闭目录时，清理本地任务与镜像字段。
    func resetMirrorFromEngine() {
        cancelSwiftTasks()
        runner = nil
        fileSelection = ChangesetFileSelection()
        syncFullFromEngine()
    }

    /// 旧视图的迟到回调不能改变新提交的可见集合。
    func setVisible(_ path: String, visible: Bool, identity: UUID) {
        guard
            let ticket = core.setVisible(
                path,
                visible: visible,
                identity: identity,
                warningKilobytesOverride: warningKilobytes?()
            )
        else { return }

        startLoad(ticket: ticket)
    }

    /// 每项使用自己的真实新旧路径，图片与语法着色不会读到相邻文件。
    func source(for file: CommitFileChange) -> CommitFileDiffSource? {
        guard let runner, let commit else {
            return nil
        }

        return CommitFileDiffSource(runner: runner, commit: commit.id, file: file)
    }

    /// 偏好变化只重读当前可见补丁，保留变更列表与已知对象能力。
    func reloadDiffs() {
        cancelSwiftTasks()
        diffs = [:]
        failures = [:]

        let tickets = core.reloadDiffs(warningKilobytesOverride: warningKilobytes?())
        let snapshot = core.snapshot
        requests = snapshot.requests
        loadingPaths = snapshot.loadingPaths

        for ticket in tickets {
            startLoad(ticket: ticket)
        }
    }

    /// 显式重试或 Show Diff 仅替换这一文件的读取。
    func load(_ path: String, showLarge: Bool = false, records: Bool = true, retry: Bool = false) {
        guard
            let ticket = core.beginLoad(
                path,
                showLarge: showLarge,
                records: records,
                retry: retry,
                warningKilobytesOverride: warningKilobytes?()
            )
        else { return }

        startLoad(ticket: ticket)
    }

    /// 换目标、提交或仓库时取消全部任务并丢弃可见登记。
    func close() {
        cancelSwiftTasks()
        runner = nil
        _ = core.close()
        fileSelection = ChangesetFileSelection()
        syncFullFromEngine()
    }
}

// MARK: - Private

extension FileHistoryDirectoryState {
    /// 启动单文件加载任务并按请求身份回写状态。
    private func startLoad(ticket: HeadlessDirectoryFileLoadTicket) {
        guard let runner else {
            return
        }

        let path = ticket.path
        tasks[path]?.cancel()
        requests[path] = ticket.requestID
        loadingPaths.insert(path)
        failures[path] = nil

        tasks[path] = Task { [weak self] in
            await self?.performLoad(ticket: ticket, runner: runner)
        }
    }

    /// 异步执行单文件对象能力与补丁加载并按请求身份回写状态。
    private func performLoad(
        ticket: HeadlessDirectoryFileLoadTicket,
        runner: GitRunner
    ) async {
        let path = ticket.path
        let core = core

        do {
            let prepared = try await activities.recordRead(
                [.read(.commitDiffs)],
                in: runner.location,
                records: ticket.records
            ) {
                try await runner.withHistoryFFI { ffiRunner, token in
                    try await core.prepareLoadRead(
                        runner: ffiRunner,
                        ticket: ticket,
                        cancelToken: token
                    )
                }
            }

            try applyPreparedLoadRead(ticket: ticket, prepared: prepared)
        } catch {
            let cancelled = Task.isCancelled
                || error is CancellationError
                || ((error as? GitError)?.isCancelled ?? false)

            let stillCurrent = core.failLoadRead(ticket: ticket, cancelled: cancelled)

            guard stillCurrent, requests[path] == ticket.requestID else {
                return
            }

            if !cancelled {
                failures[path] = CoreFailure(error: error, opening: false, location: runner.location)
            }

            loadingPaths.remove(path)
            tasks[path] = nil
        }
    }

    /// 在 `prepareLoadRead` 返回后同步提交目录单文件结果或走取消收尾，确保双侧 `loadingPaths` 与任务表同步清零。
    func applyPreparedLoadRead(
        ticket: HeadlessDirectoryFileLoadTicket,
        prepared: HeadlessPreparedDirectoryFileLoad
    ) throws {
        let path = ticket.path

        guard requests[path] == ticket.requestID, !Task.isCancelled else {
            if core.failLoadRead(ticket: ticket, cancelled: true), requests[path] == ticket.requestID {
                loadingPaths.remove(path)
                tasks[path] = nil
            }

            return
        }

        let outcome = try core.commitLoadRead(
            ticket: ticket,
            prepared: prepared,
            cancelled: false
        )

        if
            requests[path] == ticket.requestID,
            outcome.loadingRemoved || !core.snapshot.loadingPaths.contains(path)
        {
            loadingPaths.remove(path)
            tasks[path] = nil
        }

        guard outcome.applied else {
            return
        }

        if let target = outcome.target {
            targets[path] = target
        }

        if let diff = outcome.diff {
            diffs[path] = diff
        }
    }

    /// 取消全部本地 Swift 异步读取任务。
    private func cancelSwiftTasks() {
        for task in tasks.values {
            task.cancel()
        }

        tasks = [:]
    }

    /// 将无头核心当前目录快照全量同步到 `@Observable` 镜像属性。
    private func syncFullFromEngine() {
        let snapshot = core.snapshot
        isSyncingFromEngine = true
        defer { isSyncingFromEngine = false }

        identity = snapshot.identity
        commit = snapshot.commit
        files = snapshot.files
        expandedPaths = snapshot.expandedPaths
        requests = snapshot.requests
        loadingPaths = snapshot.loadingPaths
        targets = core.targets
        diffs = [:]
        failures = [:]
    }
}
