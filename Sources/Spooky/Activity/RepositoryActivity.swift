import Foundation
import Observation
import SpookyMacAdapters
import SpookyServices

// MARK: - ActivityNoteEntry

/// 附加在 Activity 记录中的结构化说明条目及其所属输出流与换行格式。
struct ActivityNoteEntry: Equatable, Sendable {
    /// 结构化日志条目。
    let note: ActivityLogNote

    /// 是否归属标准错误流（false 表示标准输出流）。
    let isError: Bool

    /// 渲染前是否补前置换行。
    let leadingNewline: Bool

    /// 渲染后是否补尾随换行。
    let trailingNewline: Bool

    /// 构造结构化日志条目。
    init(
        _ note: ActivityLogNote,
        isError: Bool = false,
        leadingNewline: Bool = false,
        trailingNewline: Bool = false
    ) {
        self.note = note
        self.isError = isError
        self.leadingNewline = leadingNewline
        self.trailingNewline = trailingNewline
    }
}

// MARK: - RepositoryActivity

/// 一次 Git 操作或托管服务请求的日志和状态，完成后仍可在 Activity 查看。
@MainActor
@Observable
final class RepositoryActivity: Identifiable {
    /// 活动的稳定身份，也是保存文件的文件名。
    let id: UUID

    /// 记录所在的页。
    let kind: ActivityKind

    /// 带主机前缀的仓库身份；校验账号这类不属于仓库的托管服务请求为 nil。
    let repository: RepositoryLocation?

    /// 从本机读回的记录，不是本次运行里发生的。
    let isRestored: Bool

    /// 结构化操作描述符；从旧版归档读回且无描述符时为 nil。
    let operation: OperationDescriptor?

    /// 升级前旧归档中遗留的纯文本标题；新记录为 nil。
    let legacyTitle: String?

    /// 开始时间；排队的写操作开始执行时改成开始执行的时刻。
    var started: Date

    /// Remote 页记录连接的对象；其余两页的记录与较早保存的 Remote 记录为 nil。
    ///
    /// 获取全部远端的记录开始时还没有远端名，开始获取第一个远端时由 `WriteActivity` 补上。
    var target: ActivityTarget?

    /// 结束时间，由 `RepositoryActivities.finish` 写入；进行中与从本机读回的记录为 nil。
    var ended: Date? = nil

    /// 进行中、等待中、完成、失败、取消、已跳过或同步步骤的结构化状态。
    var status = ActivityStatus.running

    /// 在写队列里等待时就结束了（取消或已跳过），没有执行；侧边栏的活动区据此再列它 4 s。
    var endedWhileWaiting = false

    /// 整体的完成比例，0–1：按传输方向取几个阶段，各阶段最新的百分比求平均，没出现过的阶段算 0；还没出现任何阶段时为 nil。
    private(set) var progress: Double? = nil

    /// 各阶段最新的百分比，以阶段名为键。
    private var stagePercents: [String: Int] = [:]

    /// 正在运行时提供取消入口，结束后清空。
    var cancel: (() -> Void)?

    /// 核心层附加的结构化日志条目，由 UI 壳层按当前语言渲染。
    private(set) var noteEntries: [ActivityNoteEntry] = []

    /// stdout 与 stderr 分别积累字节，避免 UTF-8 跨块乱码。
    private var stdout = ActivityOutput()

    /// 原始 stderr 进度。
    private var stderr = ActivityOutput()

    /// 已完成、失败、取消或已跳过；进行中的同步把状态换成了步骤，仍算进行中，排队等待的也不算结束。
    var isEnded: Bool {
        status.isEnded
    }

    /// 从开始到结束的秒数；还没结束或从本机读回的记录为 nil。
    var elapsed: TimeInterval? {
        ended.map { $0.timeIntervalSince(started) }
    }

    /// 原始标准输出文本。
    var rawStandardOutput: String {
        String(decoding: stdout.data, as: UTF8.self)
    }

    /// 原始标准错误文本。
    var rawStandardError: String {
        String(decoding: stderr.data, as: UTF8.self)
    }

    /// 原始输出流中最后一个给人读的非空行。
    var rawLastLine: String? {
        stderr.lastLine() ?? stdout.lastLine { RemoteReferenceUpdate(fetchLine: $0) == nil }
    }

    /// 保存到本机的内容；没有仓库的记录不保存。
    var record: ActivityRecord? {
        guard let repository else {
            return nil
        }

        return ActivityRecord(
            id: id,
            kind: kind,
            target: target,
            repository: repository,
            operation: operation,
            legacyTitle: legacyTitle,
            started: started,
            status: status,
            stdout: stdout.data,
            stderr: stderr.data
        )
    }

    /// 对应的无头活动引擎条目快照。
    var coreEntry: HeadlessActivityEntry {
        HeadlessActivityEntry(
            id: id,
            kind: kind,
            target: target,
            repository: repository,
            isRestored: isRestored,
            operation: operation,
            legacyTitle: legacyTitle,
            started: started,
            ended: ended,
            status: status,
            stdout: stdout.data,
            stderr: stderr.data
        )
    }

    /// 建立一个进行中的记录。
    init(
        kind: ActivityKind,
        repository: RepositoryLocation?,
        operation: OperationDescriptor,
        started: Date = Date(),
        target: ActivityTarget? = nil
    ) {
        id = UUID()
        self.kind = kind
        self.repository = repository
        isRestored = false
        self.operation = operation
        legacyTitle = nil
        self.started = started
        self.target = target
    }

    /// 建立一条进行中的写操作记录：连接远端的记在 Remote 页，其余的记在 Repository 页。
    convenience init(repository: RepositoryLocation, operation: OperationDescriptor, target: ActivityTarget?) {
        self.init(
            kind: target == nil ? .repository : .remote,
            repository: repository,
            operation: operation,
            target: target
        )
    }

    /// 用保存在本机的内容还原一条已结束的记录。
    init(record: ActivityRecord) {
        id = record.id
        kind = record.kind
        repository = record.repository
        isRestored = true
        operation = record.operation
        legacyTitle = record.legacyTitle
        started = record.started
        target = record.target
        status = record.status
        stdout = ActivityOutput(data: record.stdout)
        stderr = ActivityOutput(data: record.stderr)
    }

    /// 从无头活动引擎恢复的条目构造只读历史记录。
    convenience init?(entry: HeadlessActivityEntry) {
        guard let repository = entry.repository else {
            return nil
        }

        self.init(
            record: ActivityRecord(
                id: entry.id,
                kind: entry.kind,
                target: entry.target,
                repository: repository,
                operation: entry.operation,
                legacyTitle: entry.legacyTitle,
                started: entry.started,
                status: entry.status,
                stdout: entry.stdout,
                stderr: entry.stderr
            )
        )
    }

    /// 执行器已经脱敏，此处只按管道追加原始数据，整段保留；stderr 改写过的行里有进度阶段时更新进度。
    func append(_ output: GitOutputEvent) {
        switch output {
        case .standardOutput(let data):
            stdout.append(data)

        case .standardError(let data):
            updateProgress(with: stderr.append(data))
        }
    }

    /// 追加一条结构化日志说明，由表现层按当前语言渲染。
    func appendNote(
        _ note: ActivityLogNote,
        isError: Bool = false,
        leadingNewline: Bool = false,
        trailingNewline: Bool = false
    ) {
        noteEntries.append(
            ActivityNoteEntry(
                note,
                isError: isError,
                leadingNewline: leadingNewline,
                trailingNewline: trailingNewline
            )
        )
    }

    /// 委托 Rust 解析 stderr 进度行并更新阶段百分比与平均进度。
    private func updateProgress(with text: String) {
        let updated = HeadlessActivityEngine.parseTransferProgress(
            isPush: target?.transfer == .push,
            stagePercents: stagePercents,
            stderrChunk: text
        )

        stagePercents = updated.stagePercents

        if let progress = updated.progress {
            self.progress = progress
        }
    }
}

// MARK: - RepositoryActivities

/// Activity 跨窗口保留记录：7 天保留期、100 条淘汰、归档与增减基准委托给无头 ``HeadlessActivityEngine``。
@MainActor
@Observable
final class RepositoryActivities {
    /// Repository 页保留的条数上限，超出时先删最早的已结束记录。
    static let repositoryLimit = HeadlessActivityEngine.repositoryLimit

    /// Remote 记录保存的时长，开始于此前的记录被删掉。
    static let retention = HeadlessActivityEngine.retention

    /// App 运行期间删一次过期 Remote 记录的间隔。
    static let expiryInterval = Duration.seconds(300)

    /// 底层无头活动引擎。
    @ObservationIgnored
    let core: HeadlessActivityEngine

    /// 最新活动排在最前面。
    var items: [RepositoryActivity] = []

    /// 读取增减计数的基准缓存（用于兼容注入自定义 `baselineArchive` 的场景）。
    @ObservationIgnored
    var baselines: [RepositoryLocation: [ActivityInventory: [String: String]]] = [:]

    /// 基准在本机的保存位置；设置后同步到底层无头引擎。
    @ObservationIgnored
    var baselineArchive: ActivityBaselineArchive? = nil {
        didSet {
            core.setBaselineDirectory(baselineArchive?.directory)
        }
    }

    /// 最近一次把基准写回本机的任务；后一次写入等前一次写完，文件里总是较新的基准。
    @ObservationIgnored
    var baselineWrite: Task<Void, Never>? = nil

    /// Remote 记录的保存位置；没有设置时使用 `core` 默认配置或内存。
    private var archive: ActivityArchive? = nil

    /// 构造活动记录存储，默认使用独立的无头活动引擎。
    ///
    /// - Parameter core: 无头活动引擎实例。
    init(core: HeadlessActivityEngine = HeadlessActivityEngine()) {
        self.core = core
        archive = core.archiveDirectory.map(ActivityArchive.init(directory:))
        baselineArchive = core.baselineDirectory.map { ActivityBaselineArchive(directory: $0) }
    }

    /// 新活动插到最前；Repository 页超过上限时由无头引擎淘汰最早的已结束记录，进行中的保留。
    func insert(_ activity: RepositoryActivity) {
        core.insert(activity.coreEntry)
        items.insert(activity, at: 0)

        guard activity.kind == .repository else {
            return
        }

        let keptIDs = Set(core.items().map(\.id))
        items.removeAll { !keptIDs.contains($0.id) }
    }

    /// 记录结束：记下结束时间、清掉取消入口；设了保存位置时把 Remote 记录写进去。
    func finish(_ activity: RepositoryActivity) {
        let ended = Date()
        activity.ended = ended
        activity.cancel = nil
        core.finish(activity.id, status: activity.status, ended: ended)

        guard
            activity.kind == .remote,
            let archive,
            let record = activity.record
        else {
            return
        }

        archive.save(record)
    }

    /// 排队等待中的记录未执行即结束：记下结束时间与等待结束标记，不写磁盘归档。
    func finishWaiting(_ activity: RepositoryActivity) {
        let ended = Date()
        activity.ended = ended
        activity.cancel = nil
        activity.endedWhileWaiting = true
        core.finishWaiting(activity.id, status: activity.status, ended: ended)
    }

    /// 排队等待中的记录轮到开始执行时切入运行态，并更新开始时刻。
    func markRunning(_ activity: RepositoryActivity, started: Date = Date()) {
        activity.status = .running
        activity.started = started
        activity.endedWhileWaiting = false
        core.markRunning(activity.id, started: started)
    }

    /// 从列表及底层活动引擎移除指定记录。
    func remove(_ activity: RepositoryActivity) {
        items.removeAll { $0 === activity }
        _ = core.remove(activity.id)
    }

    /// 把一次托管服务请求记进 Service 页：开始时插入进行中的记录，结束时按结果写状态与结构化错误日志。
    func recordHosting<Value>(
        operation: OperationDescriptor,
        repository: RepositoryLocation?,
        log: (Value) -> String? = { _ in nil },
        _ request: () async throws -> Value
    ) async throws -> Value {
        let activity = RepositoryActivity(kind: .service, repository: repository, operation: operation)
        insert(activity)

        // 成功、失败与取消都在返回之前结束记录
        defer { finish(activity) }

        do {
            let value = try await request()

            if let message = log(value), !message.isEmpty {
                activity.append(.standardOutput(Data(message.utf8)))
            }

            activity.status = .finished
            return value
        } catch {
            // 换远端、关仓库或关对话框取消的请求不算失败，日志不写错误说明
            if Task.isCancelled || error is CancellationError {
                activity.status = .cancelled
                throw error
            }

            // 日志写入结构化核心错误，由表现层按当前语言渲染原文
            let failure = CoreFailure(error: error, opening: false, location: repository)
            activity.appendNote(.failure(failure), isError: true)
            activity.status = .failed
            throw error
        }
    }

    /// 清除一页里已结束的记录，进行中的保留；Remote 记录同时删掉保存的文件。
    func clearEnded(_ kind: ActivityKind) {
        core.clearEnded(kind)
        remove { $0.kind == kind && $0.isEnded }
    }

    /// App 启动时设好保存位置并读回已保存的 Remote 记录，之后每 300 秒删一次过期记录。
    func startSaving(in directory: URL) {
        core.setArchiveDirectory(directory)
        archive = ActivityArchive(directory: directory)

        Task {
            await restore(from: directory)

            while !Task.isCancelled {
                try? await Task.sleep(for: Self.expiryInterval)
                removeExpired()
            }
        }
    }

    /// 设好保存位置，在后台读回已保存的记录，按开始时间从新到旧接在列表后面；读回时删掉过期的记录。
    func restore(from directory: URL, now: Date = Date()) async {
        archive = ActivityArchive(directory: directory)
        let restored = await core.restore(from: directory, now: now)

        // 读回期间结束的记录已经在列表里，不重复加入
        let known = Set(items.map(\.id))

        items += restored
            .filter { !known.contains($0.id) }
            .compactMap(RepositoryActivity.init(entry:))
    }

    /// 删掉开始于保存时长之前的已结束 Remote 记录与它们的文件。
    func removeExpired(now: Date = Date()) {
        _ = core.removeExpired(now: now)
        let cutoff = now.addingTimeInterval(-Self.retention)
        remove { $0.kind == .remote && $0.isEnded && $0.started < cutoff }
    }

    /// 从列表里删掉符合条件的记录；Remote 记录同时删掉保存的文件。
    private func remove(where matches: (RepositoryActivity) -> Bool) {
        let removed = items.filter(matches)
        items.removeAll(where: matches)

        for activity in removed where activity.kind == .remote {
            archive?.delete(activity.id)
        }
    }
}

// MARK: - ActivityOutput

/// 一路输出整理后的字节：`\n` 结束当前行，`\r` 之后再来的字符覆盖当前行，进度刷新不会越积越多。
private struct ActivityOutput {
    /// 换行。
    private static let newline = UInt8(ascii: "\n")

    /// 回车，进度输出用它回到行首。
    private static let carriageReturn = UInt8(ascii: "\r")

    /// 整理后的字节，不含回车。
    private(set) var data: Data

    /// 当前行在 `data` 里的起点。
    private var lineStart: Int

    /// 上一个字节是回车；跨数据块保留，回车恰好落在块末尾时下一块仍会覆盖当前行。
    private var returned = false

    /// 从已整理好的字节接着写，当前行从最后一个换行之后开始。
    init(data: Data = Data()) {
        self.data = data
        lineStart = data.lastIndex(of: Self.newline).map { $0 + 1 } ?? 0
    }

    /// 最后一个不只有空白、又符合条件的行，原样返回；没有这样的行时为 nil。
    func lastLine(where isIncluded: (String) -> Bool = { _ in true }) -> String? {
        var end = data.endIndex

        // 从末尾逐行向前找，只解码扫过的行
        while end > data.startIndex {
            let start = data[..<end].lastIndex(of: Self.newline).map { $0 + 1 } ?? data.startIndex
            let line = String(decoding: data[start ..< end], as: UTF8.self)

            if !line.trimmingCharacters(in: .whitespaces).isEmpty, isIncluded(line) {
                return line
            }

            end = max(start - 1, data.startIndex)
        }

        return nil
    }

    /// 追加一块原始输出。
    @discardableResult
    mutating func append(_ chunk: Data) -> String {
        let touched = lineStart
        var start = chunk.startIndex

        for index in chunk.indices where chunk[index] == Self.newline || chunk[index] == Self.carriageReturn {
            write(chunk[start ..< index])
            start = index + 1

            // 回车只记下标记，等下一个普通字符再清掉当前行
            if chunk[index] == Self.carriageReturn {
                returned = true
                continue
            }

            data.append(Self.newline)
            lineStart = data.count
            returned = false
        }

        write(chunk[start...])

        return String(decoding: data[touched...], as: UTF8.self)
    }

    /// 写入一段不含换行与回车的字节；上一个字节是回车时先删掉当前行。
    private mutating func write(_ bytes: Data) {
        guard !bytes.isEmpty else {
            return
        }

        if returned {
            data.removeSubrange(lineStart...)
            returned = false
        }

        data.append(bytes)
    }
}
