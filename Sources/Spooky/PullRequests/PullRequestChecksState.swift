import Foundation
import Observation
import SpookyMacAdapters

// MARK: - PullRequestChecksState

/// 请求的 CI/CD 状态，包括列表各行的整体状态、所选请求的检查项，以及展开项的步骤与日志。
///
/// 列表接口不带 CI/CD 状态，按请求各读一次；所选请求的状态在还有等待中或运行中的项时自动刷新，
/// 展开的项会一并更新，已经离开当前选择的读取结果会被丢弃。
@MainActor
@Observable
final class PullRequestChecksState {
    /// 一个请求的整体状态上次读取时的源分支提交与时刻。
    private struct Reading {
        /// 读取时请求的源分支提交。
        let sha: String

        /// 读完的时刻。
        let date: Date
    }

    /// 自动刷新的间隔。
    nonisolated static let refreshInterval = Duration.seconds(15)

    /// 日志逐段显示，一段的行数。
    nonisolated static let logChunkLines = 100

    /// 列表里同时读取状态的请求数。
    private static let concurrency = 4

    /// 列表里各请求 CI/CD 的整体状态；没有检查或流水线、还没读到的请求不在其中。
    private(set) var states: [PullRequestID: PullRequestCheckState] = [:]

    /// 所选请求的 CI/CD 状态；还没读到时为 nil。
    private(set) var selected: PullRequestChecks? = nil

    /// 读取所选请求状态的失败；自动刷新失败时已读到的状态保留。
    private(set) var failure: CoreFailure? = nil

    /// 所选请求里展开的各项，按项的身份。
    private(set) var expandedChecks: Set<String> = []

    /// 已读到的日志，按项的身份存放；每项是从头到尾的各段，一段至多 ``logChunkLines`` 行。
    private(set) var logs: [String: [String]] = [:]

    /// 读取日志的失败，按项的身份存放。
    private(set) var logFailures: [String: CoreFailure] = [:]

    /// 已读到的作业步骤，按项的身份存放。
    private(set) var steps: [String: [PullRequestCheckStep]] = [:]

    /// 首次读取作业步骤的失败，按项的身份存放。
    private(set) var stepFailures: [String: CoreFailure] = [:]

    /// 两次自动刷新之间的等待；测试换成由测试放行的一份。
    @ObservationIgnored
    var wait: @Sendable () async throws -> Void = { try await Task.sleep(for: refreshInterval) }

    /// 各请求的整体状态上次读取的记录，读取失败的也记。
    @ObservationIgnored
    private var readings: [PullRequestID: Reading] = [:]

    /// 读取列表各行状态的任务，每读到一页请求起一个。
    @ObservationIgnored
    private(set) var listTasks: [Task<Void, Never>] = []

    /// 读取各项日志的任务，按项的身份存放。
    @ObservationIgnored
    private(set) var logTasks: [String: Task<Void, Never>] = [:]

    /// 正在读取各项步骤的任务，按项的身份存放。
    @ObservationIgnored
    private(set) var stepTasks: [String: Task<Void, Never>] = [:]

    /// 列表从头读取或关闭时递增，丢弃迟到的整体状态。
    @ObservationIgnored
    private var listGeneration = 0

    /// 换一个所选请求或关闭时递增，丢弃迟到的所选请求状态。
    @ObservationIgnored
    private var selectionGeneration = 0

    /// 读取检查结果、步骤与日志的活动列表。
    private let activities: RepositoryActivities

    /// 沿用所属仓库的活动列表。
    init(activities: RepositoryActivities) {
        self.activities = activities
    }

    /// 读取一页请求 CI/CD 的整体状态，读到一个记下一个；一页合成 Activity 里的一条记录。
    ///
    /// 一分钟内读过、源分支提交没变、也不在等待或运行中的请求不再读。
    ///
    /// - Parameters:
    ///   - requests: 这一页的请求。
    ///   - restarts: 列表从头读取，取消还没读完的各页。
    ///   - client: 账号的客户端。
    ///   - repository: 列表所属的仓库，记进 Activity。
    func loadStates(
        of requests: [PullRequest],
        restarts: Bool,
        client: HostingClient,
        repository: RepositoryLocation?
    ) {
        if restarts {
            cancelList()
        }

        let now = Date()

        let pending = requests.filter { request in
            guard let reading = readings[request.id], reading.sha == request.source.sha else {
                return true
            }

            return (states[request.id]?.isActive ?? false) || now.timeIntervalSince(reading.date) >= 60
        }

        guard !pending.isEmpty else { return }

        let generation = listGeneration

        listTasks.append(
            Task { [weak self] in
                await self?.recordStates(of: pending, client: client, repository: repository, generation: generation)
            }
        )
    }

    /// 读取所选请求的 CI/CD 状态；只要还有等待中或运行中的项，就每隔 ``refreshInterval`` 再读一次，直到任务被取消。
    ///
    /// 第一次读取记进 Activity，自动刷新不记；读取失败时停下并记下失败。列表里这个请求的整体状态随之更新，
    /// 展开的项随检查状态更新步骤或日志。
    ///
    /// - Parameters:
    ///   - request: 所选的请求。
    ///   - client: 账号的客户端。
    ///   - repository: 请求所属的仓库，记进 Activity。
    func watch(_ request: PullRequest, client: HostingClient, repository: RepositoryLocation?) async {
        let generation = selectionGeneration
        var records = true

        while !Task.isCancelled, generation == selectionGeneration {
            do {
                let checks = try await read(request, client: client, repository: repository, records: records)

                guard !Task.isCancelled, generation == selectionGeneration else { return }

                let previous = selected

                selected = checks
                failure = nil
                refreshExpanded(from: previous, to: checks, client: client)
                states[request.id] = checks.state
                readings[request.id] = Reading(sha: request.source.sha, date: Date())

                guard checks.isActive else { return }

                try await wait()
            } catch {
                guard !Task.isCancelled, generation == selectionGeneration else { return }

                failure = CoreFailure(error: error, opening: false, location: nil)
                return
            }

            records = false
        }
    }

    /// 换一个所选请求或离开 CI/CD 分段时，取消读取并清掉详情状态。
    func clearSelected() {
        // 先作废本轮读取，再撤销展开项，避免迟到的响应恢复旧内容。
        selectionGeneration += 1
        selected = nil
        failure = nil

        for id in expandedChecks { collapse(id) }
    }

    /// 关闭仓库或换远端时清空并取消列表各行的读取。
    func close() {
        cancelList()
        states = [:]
        readings = [:]
        clearSelected()
    }
}

// MARK: - Expanded Checks

extension PullRequestChecksState {
    /// 日志的各行按 ``logChunkLines`` 行一段接成文字，逐段显示时只排版看得见的几段。
    nonisolated static func chunks(of lines: [String]) -> [String] {
        stride(from: 0, to: lines.count, by: logChunkLines).map {
            lines[$0 ..< min($0 + logChunkLines, lines.count)].joined(separator: "\n")
        }
    }

    /// 展开时读取步骤或日志并记进 Activity；收起时结束读取并释放这项的内容。
    ///
    /// - Parameters:
    ///   - expanded: 展开还是收起。
    ///   - check: 所选请求里可以展开的一项。
    ///   - client: 账号的客户端。
    ///   - repository: 请求所属的仓库，记进 Activity。
    func setExpanded(
        _ expanded: Bool,
        _ check: PullRequestCheck,
        client: HostingClient,
        repository: RepositoryLocation?
    ) {
        guard expanded else {
            collapse(check.id)
            return
        }

        guard
            let current = selected?.items.first(where: { $0.id == check.id }),
            current.isExpandable
        else { return }

        // 用最新一轮检查结果决定读取内容，展开按钮可能仍持有刷新前的一项。
        expandedChecks.insert(check.id)

        if current.logPath != nil {
            loadLog(of: current, client: client, repository: repository, records: true)
        } else {
            loadSteps(of: current, client: client, repository: repository, records: true)
        }
    }

    /// 收起一项，释放任务和已读内容；下次展开会重新读取。
    private func collapse(_ id: String) {
        expandedChecks.remove(id)
        logTasks.removeValue(forKey: id)?.cancel()
        stepTasks.removeValue(forKey: id)?.cancel()
        logs[id] = nil
        logFailures[id] = nil
        steps[id] = nil
        stepFailures[id] = nil
    }

    /// 读取一项的日志；自动刷新时不记进 Activity，失败了留着已读到的日志。
    ///
    /// - Parameters:
    ///   - check: 展开的一项。
    ///   - client: 账号的客户端。
    ///   - repository: 请求所属的仓库，记进 Activity。
    ///   - records: 记进 Activity；自动刷新时为 false。
    private func loadLog(
        of check: PullRequestCheck,
        client: HostingClient,
        repository: RepositoryLocation?,
        records: Bool
    ) {
        let generation = selectionGeneration
        let id = check.id

        logTasks[id]?.cancel()
        logFailures[id] = nil

        logTasks[id] = Task { [weak self, activities] in
            do {
                let log =
                    if records {
                        try await activities.recordHosting(
                            operation: .hosting(.loadCheckLog),
                            repository: repository
                        ) {
                            try await client.log(of: check)
                        }
                    } else {
                        try await client.log(of: check)
                    }

                guard let self, !Task.isCancelled, generation == selectionGeneration else { return }

                // 完整日志就绪后，这次作业的步骤可以释放。
                logs[id] = Self.chunks(of: log?.lines ?? [])
                steps[id] = nil
                stepFailures[id] = nil
            } catch {
                guard
                    let self, !Task.isCancelled, generation == selectionGeneration,
                    records || logs[id] == nil
                else { return }

                logFailures[id] = CoreFailure(error: error, opening: false, location: nil)
            }
        }
    }

    /// 读取一项的步骤；自动刷新沿用已读到的进度，并让上一轮尚未结束的读取继续完成。
    private func loadSteps(
        of check: PullRequestCheck,
        client: HostingClient,
        repository: RepositoryLocation?,
        records: Bool
    ) {
        let generation = selectionGeneration
        let id = check.id

        guard stepTasks[id] == nil else { return }

        if records { stepFailures[id] = nil }

        stepTasks[id] = Task { [weak self, activities] in
            let result: Result<[PullRequestCheckStep]?, any Error>

            do {
                let progress =
                    if records {
                        try await activities.recordHosting(operation: .hosting(.loadCheckSteps), repository: repository) {
                            try await client.steps(of: check)
                        }
                    } else {
                        try await client.steps(of: check)
                    }

                result = .success(progress)
            } catch {
                result = .failure(error)
            }

            guard let self, !Task.isCancelled, generation == selectionGeneration else { return }

            // 保留上一份成功内容，只有还未读到步骤时才显示失败。
            stepTasks[id] = nil

            switch result {
            case .success(let progress):
                steps[id] = progress ?? []
                stepFailures[id] = nil

            case .failure(let error):
                if steps[id] == nil { stepFailures[id] = CoreFailure(error: error, opening: false, location: nil) }
            }
        }
    }

    /// 自动刷新后收起消失或不可展开的作业，其余沿用展开状态更新内容。
    private func refreshExpanded(from previous: PullRequestChecks?, to current: PullRequestChecks, client: HostingClient) {
        let ids = Set(current.items.filter(\.isExpandable).map(\.id))

        for id in expandedChecks.subtracting(ids) { collapse(id) }

        guard let previous else { return }

        for check in current.items where expandedChecks.contains(check.id) {
            if check.logPath != nil {
                // GitHub 作业结束时作废在途的步骤读取，保留展开状态并改读完整日志。
                stepTasks.removeValue(forKey: check.id)?.cancel()

                let before = previous.items.first { $0.id == check.id }

                if before?.logPath != check.logPath || before?.state != check.state || check.state.isActive {
                    loadLog(of: check, client: client, repository: nil, records: false)
                }
            } else {
                loadSteps(of: check, client: client, repository: nil, records: false)
            }
        }
    }
}

// MARK: - Private

extension PullRequestChecksState {
    /// 一个请求，与它的整体状态或读取的失败。
    private typealias StateResult = (request: PullRequest, state: Result<PullRequestCheckState?, any Error>)

    /// 读出一个请求的整体状态；失败留在结果里，不打断同一页其余请求的读取。
    private nonisolated static func state(of request: PullRequest, client: HostingClient) async -> StateResult {
        do {
            return (request, .success(try await client.checkState(for: request)))
        } catch {
            return (request, .failure(error))
        }
    }

    /// 把一页请求整体状态的读取记成 Activity 里的一条；读取的失败只留在这条记录里。
    private func recordStates(
        of requests: [PullRequest],
        client: HostingClient,
        repository: RepositoryLocation?,
        generation: Int
    ) async {
        _ = try? await activities.recordHosting(
            operation: .hosting(.loadChecks),
            repository: repository
        ) {
            try await readStates(of: requests, client: client, generation: generation)
        }
    }

    /// 逐个读出请求的整体状态，同时最多读 `concurrency` 个；读取失败的请求保留已读到的状态。
    ///
    /// 全部读完后抛出遇到的第一个失败，这一页的记录随之算失败。
    private func readStates(of requests: [PullRequest], client: HostingClient, generation: Int) async throws {
        var failure: (any Error)? = nil

        await withTaskGroup(of: StateResult.self) { group in
            var remaining = requests.makeIterator()

            // 先放进同时读取的个数，之后每读完一个再放进一个
            for _ in 0 ..< Self.concurrency {
                guard let request = remaining.next() else { break }
                group.addTask { await Self.state(of: request, client: client) }
            }

            for await result in group {
                if let request = remaining.next() {
                    group.addTask { await Self.state(of: request, client: client) }
                }

                guard generation == listGeneration else { continue }

                readings[result.request.id] = Reading(sha: result.request.source.sha, date: Date())

                switch result.state {
                case .success(let state): states[result.request.id] = state
                case .failure(let error): failure = failure ?? error
                }
            }
        }

        if let failure {
            throw failure
        }
    }

    /// 读一次所选请求的 CI/CD 状态；要记录时记进 Activity 的 Service 页。
    private func read(
        _ request: PullRequest,
        client: HostingClient,
        repository: RepositoryLocation?,
        records: Bool
    ) async throws -> PullRequestChecks {
        guard records else {
            return try await client.checks(for: request)
        }

        return try await activities.recordHosting(
            operation: .hosting(.loadChecks),
            repository: repository
        ) {
            try await client.checks(for: request)
        }
    }

    /// 取消列表各行还没读完的读取。
    private func cancelList() {
        listGeneration += 1
        for listTask in listTasks { listTask.cancel() }
        listTasks = []
    }
}
