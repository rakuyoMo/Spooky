import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessActivityEntry

/// 跨窗口活动引擎中单条活动记录的无头领域值表示。
public struct HeadlessActivityEntry: Sendable, Equatable, Identifiable {
    /// 活动唯一标识。
    public let id: UUID

    /// 所在分页类型。
    public let kind: ActivityKind

    /// Remote 操作目标。
    public let target: ActivityTarget?

    /// 所属仓库位置。
    public let repository: RepositoryLocation?

    /// 是否从磁盘归档恢复。
    public let isRestored: Bool

    /// 结构化操作描述符。
    public let operation: OperationDescriptor?

    /// 兼容旧归档的纯文本操作名称。
    public let legacyTitle: String?

    /// 开始时间。
    public let started: Date

    /// 结束时间。
    public let ended: Date?

    /// 当前生命周期状态。
    public let status: ActivityStatus

    /// 是否在写队列等待阶段即被取消或跳过（用于侧边栏临时留存显示）。
    public var endedWhileWaiting: Bool

    /// 标准输出字节。
    public let stdout: Data

    /// 标准错误字节。
    public let stderr: Data

    /// 创建无头活动条目。
    public init(
        id: UUID = UUID(),
        kind: ActivityKind,
        target: ActivityTarget? = nil,
        repository: RepositoryLocation? = nil,
        isRestored: Bool = false,
        operation: OperationDescriptor? = nil,
        legacyTitle: String? = nil,
        started: Date = Date(),
        ended: Date? = nil,
        status: ActivityStatus = .running,
        endedWhileWaiting: Bool = false,
        stdout: Data = Data(),
        stderr: Data = Data()
    ) {
        self.id = id
        self.kind = kind
        self.target = target
        self.repository = repository
        self.isRestored = isRestored
        self.operation = operation
        self.legacyTitle = legacyTitle
        self.started = started
        self.ended = ended
        self.status = status
        self.endedWhileWaiting = endedWhileWaiting
        self.stdout = stdout
        self.stderr = stderr
    }
}

// MARK: - HeadlessActivityEngine

/// 跨窗口活动记录与增减计数基准的无头引擎：薄转发至 Rust ``FfiActivityEngine``。
@MainActor
public final class HeadlessActivityEngine {
    /// Repository 页保留条数上限，超出时淘汰最早的已结束记录。
    public static let repositoryLimit = 100

    /// Remote 记录持久化保留时长（7 天，秒）。
    public static let retention: TimeInterval = 7 * 24 * 60 * 60

    /// 底层 Rust 活动引擎句柄。
    package let ffi: FfiActivityEngine

    /// 配置的 Remote 归档目录（未设置或纯内存模式时为 `nil`）。
    public private(set) var archiveDirectory: URL? = nil

    /// 配置的读取基准归档目录（未设置或纯内存模式时为 `nil`）。
    public private(set) var baselineDirectory: URL? = nil

    /// 活动记录变更回调。
    public var onChange: (@MainActor () -> Void)? = nil

    /// 是否已连接到 `CoreEngine` 事件总线。
    private let hasEventBus: Bool

    /// 标记当前 FFI 调用过程中是否已收到总线推送的事件。
    private var receivedBusEvent = false

    /// 独立构造跨窗口活动引擎。
    ///
    /// - Parameters:
    ///   - archiveDirectory: 可选 Remote 归档目录。
    ///   - baselineDirectory: 可选基准归档目录。
    public init(archiveDirectory: URL? = nil, baselineDirectory: URL? = nil) {
        hasEventBus = false
        self.archiveDirectory = archiveDirectory
        self.baselineDirectory = baselineDirectory
        ffi = FfiActivityEngine(
            archiveDir: archiveDirectory?.path,
            baselineDir: baselineDirectory?.path
        )
    }

    /// 包装核心引擎持有的 ``FfiActivityEngine`` 句柄。
    ///
    /// - Parameters:
    ///   - ffi: 底层 Rust 活动引擎句柄。
    ///   - archiveDirectory: 归档目录。
    ///   - baselineDirectory: 基准目录。
    package init(
        ffi: FfiActivityEngine,
        archiveDirectory: URL?,
        baselineDirectory: URL?
    ) {
        hasEventBus = true
        self.ffi = ffi
        self.archiveDirectory = archiveDirectory
        self.baselineDirectory = baselineDirectory
    }

    /// 解析 Git stderr 传输进度，返回更新后的阶段百分比与整体平均进度。
    public static func parseTransferProgress(
        isPush: Bool,
        stagePercents: [String: Int],
        stderrChunk: String
    ) -> (stagePercents: [String: Int], progress: Double?) {
        let converted = stagePercents.mapValues { UInt32(max(0, $0)) }
        let updated = ffiActivityParseTransferProgress(
            isPush: isPush,
            stagePercents: converted,
            stderrChunk: stderrChunk
        )

        return (
            stagePercents: updated.stagePercents.mapValues(Int.init),
            progress: updated.progress
        )
    }

    /// 设置或清空 Remote 活动归档目录；传入 `nil` 时切回纯内存模式。
    public func setArchiveDirectory(_ directory: URL?) {
        archiveDirectory = directory
        ffi.setArchiveDirectory(directory: directory?.path)
    }

    /// 设置或清空读取基准归档目录；传入 `nil` 时切回纯内存模式。
    public func setBaselineDirectory(_ directory: URL?) {
        baselineDirectory = directory
        ffi.setBaselineDirectory(directory: directory?.path)
    }

    /// 设置 Remote 归档目录并在后台从磁盘恢复未过期的历史记录。
    @discardableResult
    public func restore(from directory: URL, now: Date = Date()) async -> [HeadlessActivityEntry] {
        setArchiveDirectory(directory)
        receivedBusEvent = false

        let engineFFI = ffi
        let timestamp = now.timeIntervalSince1970
        let entries = await Task.detached {
            engineFFI.restoreFromArchive(nowUnixSecs: timestamp)
        }.value
        let restored = entries.map(EngineFFI.fromFFI)

        if !hasEventBus, !restored.isEmpty {
            onChange?()
        }

        return restored
    }

    /// 返回当前全部活动记录列表拷贝。
    public func items() -> [HeadlessActivityEntry] {
        ffi.items().map(EngineFFI.fromFFI)
    }

    /// 返回指定仓库当前缓存的基准映射。
    public func baselines(for repository: RepositoryLocation) -> [ActivityInventory: [String: String]] {
        let loaded = ffi.baselinesFor(repository: EngineFFI.toFFI(repository))
        var result: [ActivityInventory: [String: String]] = [:]

        for (kind, items) in loaded {
            result[EngineFFI.fromFFI(kind)] = items
        }

        return result
    }

    /// 插入新活动记录到列表最前。
    public func insert(_ entry: HeadlessActivityEntry) {
        receivedBusEvent = false
        ffi.insert(entry: EngineFFI.toFFI(entry))

        if !hasEventBus || !receivedBusEvent {
            onChange?()
        }
    }

    /// 结束指定活动并更新状态与归档。
    public func finish(_ id: UUID, status: ActivityStatus, ended: Date = Date()) {
        receivedBusEvent = false
        ffi.finish(
            id: id.uuidString,
            status: EngineFFI.toFFI(status),
            endedUnixSecs: ended.timeIntervalSince1970
        )

        if !hasEventBus || !receivedBusEvent {
            onChange?()
        }
    }

    /// 标记等待中的记录在排队阶段即已结束（不写磁盘归档）。
    public func finishWaiting(_ id: UUID, status: ActivityStatus, ended: Date = Date()) {
        receivedBusEvent = false
        ffi.finishWaiting(
            id: id.uuidString,
            status: EngineFFI.toFFI(status),
            endedUnixSecs: ended.timeIntervalSince1970
        )

        if !hasEventBus || !receivedBusEvent {
            onChange?()
        }
    }

    /// 等待中的记录轮到开始执行时切入运行态，并更新实际开始时间戳。
    public func markRunning(_ id: UUID, started: Date = Date()) {
        receivedBusEvent = false
        ffi.markRunning(
            id: id.uuidString,
            startedUnixSecs: started.timeIntervalSince1970
        )

        if !hasEventBus || !receivedBusEvent {
            onChange?()
        }
    }

    /// 从内存中移除指定活动条目。
    @discardableResult
    public func remove(_ id: UUID) -> Bool {
        receivedBusEvent = false
        let removed = ffi.remove(id: id.uuidString)

        if removed, !hasEventBus || !receivedBusEvent {
            onChange?()
        }

        return removed
    }

    /// 筛选并排序侧边栏活动区应显示的条目标识列表。
    public func sidebarItemIDs(in repository: RepositoryLocation, now: Date = Date()) -> [UUID] {
        // swiftformat:disable:next acronyms
        ffi.sidebarItemIds(
            repository: EngineFFI.toFFI(repository),
            nowUnixSecs: now.timeIntervalSince1970
        )
        .compactMap(UUID.init(uuidString:))
    }

    /// 清除指定分页下已结束记录。
    public func clearEnded(_ kind: ActivityKind) {
        receivedBusEvent = false
        ffi.clearEnded(kind: EngineFFI.toFFI(kind))

        if !hasEventBus || !receivedBusEvent {
            onChange?()
        }
    }

    /// 在外部清空或重置归档后重新对齐内存中的持久化恢复条目与读取基准。
    public func reloadPersisted() {
        receivedBusEvent = false
        ffi.reloadPersisted()

        if !hasEventBus || !receivedBusEvent {
            onChange?()
        }
    }

    /// 无条件清空内存中的持久化活动恢复条目与读取基准。
    public func clearPersisted() {
        receivedBusEvent = false
        ffi.clearPersisted()

        if !hasEventBus || !receivedBusEvent {
            onChange?()
        }
    }

    /// 从归档恢复未过期的 Remote 记录。
    @discardableResult
    public func restoreFromArchive(now: Date = Date()) -> [HeadlessActivityEntry] {
        receivedBusEvent = false
        let restored = ffi.restoreFromArchive(nowUnixSecs: now.timeIntervalSince1970).map(EngineFFI.fromFFI)

        if !hasEventBus || !receivedBusEvent, !restored.isEmpty {
            onChange?()
        }

        return restored
    }

    /// 删除早于 7 天保留窗口的已结束 Remote 记录。
    @discardableResult
    public func removeExpired(now: Date = Date()) -> Int {
        receivedBusEvent = false
        let removed = Int(ffi.removeExpired(nowUnixSecs: now.timeIntervalSince1970))

        if !hasEventBus || !receivedBusEvent, removed > 0 {
            onChange?()
        }

        return removed
    }

    /// 与仓库基准比较计算增减个数，并将基准替换为本次清单后落盘。
    public func changes(
        of inventory: ActivityInventory,
        items: [String: String],
        in repository: RepositoryLocation
    ) -> ActivityChangeCounts {
        EngineFFI.fromFFI(
            ffi.changes(
                repository: EngineFFI.toFFI(repository),
                inventory: EngineFFI.toFFI(inventory),
                items: items
            )
        )
    }

    /// 接收事件总线推送的活动列表变更事件。
    package func handleBusChanged() {
        receivedBusEvent = true
        onChange?()
    }
}

// MARK: - Activity Record & Entry Conversions

extension EngineFFI {
    /// 将 ``ActivityRecord`` 转为 ``FfiActivityRecord``。
    static func toFFI(_ record: ActivityRecord) -> FfiActivityRecord {
        FfiActivityRecord(
            id: record.id.uuidString,
            kind: toFFI(record.kind),
            target: record.target.map(toFFI),
            repository: toFFI(record.repository),
            operationJson: encodeOperation(record.operation),
            legacyTitle: record.legacyTitle,
            startedUnixSecs: record.started.timeIntervalSince1970,
            status: toFFI(record.status),
            stdout: record.stdout,
            stderr: record.stderr
        )
    }

    /// 将 ``FfiActivityRecord`` 转为 ``ActivityRecord``。
    static func fromFFI(_ record: FfiActivityRecord) -> ActivityRecord {
        ActivityRecord(
            id: UUID(uuidString: record.id) ?? UUID(),
            kind: fromFFI(record.kind),
            target: record.target.map(fromFFI),
            repository: fromFFI(record.repository),
            operation: decodeOperation(record.operationJson),
            legacyTitle: record.legacyTitle,
            started: Date(timeIntervalSince1970: record.startedUnixSecs),
            status: fromFFI(record.status),
            stdout: record.stdout,
            stderr: record.stderr
        )
    }

    /// 将 ``HeadlessActivityEntry`` 转为 ``FfiActivityEntry``。
    static func toFFI(_ entry: HeadlessActivityEntry) -> FfiActivityEntry {
        FfiActivityEntry(
            id: entry.id.uuidString,
            kind: toFFI(entry.kind),
            target: entry.target.map(toFFI),
            repository: entry.repository.map(toFFI),
            isRestored: entry.isRestored,
            operationJson: encodeOperation(entry.operation),
            legacyTitle: entry.legacyTitle,
            startedUnixSecs: entry.started.timeIntervalSince1970,
            endedUnixSecs: entry.ended?.timeIntervalSince1970,
            status: toFFI(entry.status),
            endedWhileWaiting: entry.endedWhileWaiting,
            stdout: entry.stdout,
            stderr: entry.stderr
        )
    }

    /// 将 ``FfiActivityEntry`` 转为 ``HeadlessActivityEntry``。
    static func fromFFI(_ entry: FfiActivityEntry) -> HeadlessActivityEntry {
        HeadlessActivityEntry(
            id: UUID(uuidString: entry.id) ?? UUID(),
            kind: fromFFI(entry.kind),
            target: entry.target.map(fromFFI),
            repository: entry.repository.map(fromFFI),
            isRestored: entry.isRestored,
            operation: decodeOperation(entry.operationJson),
            legacyTitle: entry.legacyTitle,
            started: Date(timeIntervalSince1970: entry.startedUnixSecs),
            ended: entry.endedUnixSecs.map(Date.init(timeIntervalSince1970:)),
            status: fromFFI(entry.status),
            endedWhileWaiting: entry.endedWhileWaiting,
            stdout: entry.stdout,
            stderr: entry.stderr
        )
    }

    /// 序列化可选 ``OperationDescriptor`` 为 JSON 字符串。
    private static func encodeOperation(_ operation: OperationDescriptor?) -> String? {
        operation
            .flatMap { try? JSONEncoder().encode($0) }
            .map { String(decoding: $0, as: UTF8.self) }
    }

    /// 反序列化可选 JSON 字符串为 ``OperationDescriptor``。
    private static func decodeOperation(_ json: String?) -> OperationDescriptor? {
        json
            .map { Data($0.utf8) }
            .flatMap { try? JSONDecoder().decode(OperationDescriptor.self, from: $0) }
    }
}
