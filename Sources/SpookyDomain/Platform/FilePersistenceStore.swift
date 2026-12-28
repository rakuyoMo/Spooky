import Foundation
import SpookyCoreBindings
import Synchronization

// MARK: - ClearExecutionOutcome

/// 首次执行设置重置或全量清空时的结构化结果分类。
public enum ClearExecutionOutcome: Equatable, Sendable {
    /// 目标范围内的全部磁盘分桶、归档与迁移状态均已彻底清理完成。
    case succeeded

    /// 未改动任何磁盘文件即因目录锁占用或首个受阻项失败，现有存储保持原样。
    case failedNotStarted

    /// 至少已实际删除或改动过部分磁盘文件，但后续受阻项失败，剩余文件与偏好域尚未清理。
    case failedPartiallyCompleted
}

// MARK: - ClearRetryOutcome

/// 范围化重试挂起重置或清空操作后的结果分类。
public enum ClearRetryOutcome: Equatable, Sendable {
    /// 目标范围内的全部待清理分桶、归档与迁移状态均已彻底清理完成。
    case succeeded

    /// 尚未改动任何磁盘文件，因目录锁占用或文件删除 I/O 阻塞暂时失败，可继续重试。
    case transientFailure

    /// 部分磁盘文件已被删除，但剩余受阻项因暂时性故障尚未完成，可继续重试剩余项。
    case partiallyCompletedFailure

    /// 尚未改动任何磁盘文件，目标范围内检测到并发新写入导致时间线基准偏离或基准不可验证，已拒绝自动清除未知新数据。
    case conflicted

    /// 部分磁盘文件已被删除，且剩余目标范围内检测到并发新写入导致时间线基准偏离或基准不可验证。
    case partiallyCompletedConflicted
}

// MARK: - PersistenceFlushOutcome

/// 冲刷本地挂起持久化写入队列后的结构化结果分类。
public enum PersistenceFlushOutcome: Equatable, Sendable {
    /// 全部挂起写入均已成功落盘或队列本就为空。
    case succeeded

    /// 因目录锁占用或磁盘 I/O 等暂时性故障未能完成落盘，可稍后重试。
    case transientFailure

    /// 检测到不可自动合并的并发冲突，需核对最新数据后再试。
    case conflicted
}

// MARK: - FilePersistenceStore

/// 基于 Rust 跨平台结构化文件存储的持久化端口实现，支持存量偏好一次幂等迁移与零回调直连核心引擎。
public final class FilePersistenceStore: PersistencePort, Sendable {
    /// 当前宿主操作系统默认的应用数据根目录。
    public static var defaultApplicationSupportDirectory: URL {
        URL(filePath: ffiDefaultApplicationSupportDirectory(), directoryHint: .isDirectory)
    }

    /// 当前宿主操作系统默认的缓存根目录。
    public static var defaultCachesDirectory: URL {
        URL(filePath: ffiDefaultCachesDirectory(), directoryHint: .isDirectory)
    }

    /// 底层 Rust 文件持久化存储句柄，供 `SpookyDomain` 与 `SpookyServices` 零回调直连。
    package let ffi: FfiFilePersistence

    /// 保护持久化写操作后通知回调的互斥锁。
    private let writeObserver = Mutex<(@Sendable () -> Void)?>(nil)

    /// 持久化写方法返回后触发的通知回调，供上层应用引擎实时同步待保存状态。
    public var onDidWrite: (@Sendable () -> Void)? {
        get {
            writeObserver.withLock { $0 }
        }
        set {
            writeObserver.withLock { $0 = newValue }
        }
    }

    /// 应用数据根目录。
    public var applicationSupportDirectory: URL {
        URL(filePath: ffi.applicationSupportDirectory(), directoryHint: .isDirectory)
    }

    /// 缓存根目录。
    public var cachesDirectory: URL {
        URL(filePath: ffi.cachesDirectory(), directoryHint: .isDirectory)
    }

    /// 是否已完成存量数据迁移。
    public var isMigrated: Bool {
        ffi.isMigrated()
    }

    /// 当前是否仍有尚未成功落盘或尚未清理的待补偿操作。
    public var hasPendingWrites: Bool {
        ffi.hasPendingWrites()
    }

    /// 当前是否仍有可通过重试冲刷落盘的非冲突待写项。
    public var hasRetryablePendingWrites: Bool {
        ffi.hasRetryablePendingWrites()
    }

    /// 当前是否存在尚未经用户决定重试或取消的挂起重置或清空操作。
    public var hasPendingClearDecision: Bool {
        ffi.hasPendingClearDecision()
    }

    /// 使用显式指定的应用数据与缓存目录构造跨平台文件持久化存储。
    ///
    /// - Parameters:
    ///   - applicationSupportDirectory: 应用数据根目录。
    ///   - cachesDirectory: 缓存根目录；为 `nil` 时默认取应用数据目录下的 `Caches` 子目录。
    ///   - legacyFallback: 存量偏好回退读取端口（如 macOS `UserDefaultsPersistence`）。
    ///   - migrateImmediately: 构造时是否立即执行一次幂等存量数据迁移。
    public init(
        applicationSupportDirectory: URL,
        cachesDirectory: URL? = nil,
        legacyFallback: (any PersistencePort)? = nil,
        migrateImmediately: Bool = true
    ) {
        let resolvedCaches = cachesDirectory
            ?? applicationSupportDirectory.appending(path: "Caches", directoryHint: .isDirectory)

        let legacyBridge = legacyFallback.map(PersistencePortBridge.init(persistence:))

        ffi = FfiFilePersistence.withDirectories(
            applicationSupportDir: applicationSupportDirectory.path,
            cachesDir: resolvedCaches.path,
            legacyFallback: legacyBridge,
            migrateImmediately: migrateImmediately
        )
    }

    /// 使用底层 Rust 文件持久化句柄构造封装实例。
    private init(ffi: FfiFilePersistence) {
        self.ffi = ffi
    }

    /// 使用宿主系统的标准应用数据与缓存目录构造跨平台文件持久化存储。
    ///
    /// - Parameters:
    ///   - legacyFallback: 存量偏好回退读取端口。
    ///   - migrateImmediately: 构造时是否立即执行一次幂等存量数据迁移。
    public static func system(
        legacyFallback: (any PersistencePort)? = nil,
        migrateImmediately: Bool = true
    ) -> FilePersistenceStore {
        let legacyBridge = legacyFallback.map(PersistencePortBridge.init(persistence:))

        return FilePersistenceStore(
            ffi: FfiFilePersistence.system(
                legacyFallback: legacyBridge,
                migrateImmediately: migrateImmediately
            )
        )
    }

    /// 显式执行幂等存量偏好迁移；成功或已迁移返回 `true`，失败则保留旧源只读兜底并返回 `false`。
    @discardableResult
    public func migrate() -> Bool {
        ffi.migrate()
    }

    /// 主动在目录锁内补偿冲刷全部挂起写入与清理操作，并返回区分成功、暂时失败与并发冲突的结构化结果。
    @discardableResult
    public func flushPendingWritesOutcome() -> PersistenceFlushOutcome {
        switch ffi.flushPendingWritesOutcome() {
        case .succeeded: .succeeded
        case .transientFailure: .transientFailure
        case .conflicted: .conflicted
        }
    }

    /// 主动在目录锁内补偿冲刷全部挂起写入与清理操作；全部清净返回 `true`。
    @discardableResult
    public func flushPendingWrites() -> Bool {
        ffi.flushPendingWrites()
    }

    /// 返回指定持久化键当前是否挂起着不可自动合并的冲突操作。
    public func hasPendingConflict(forKey key: String) -> Bool {
        ffi.hasPendingConflict(key: key)
    }

    // swiftformat:disable acronyms

    /// 返回 `hostingAssociations` 队列中指定远端地址当前是否挂起着不可自动合并的重放冲突。
    public func hasPendingAssociationConflict(forRemote remoteURL: String) -> Bool {
        ffi.hasPendingAssociationConflictForRemote(remoteUrl: remoteURL)
    }

    /// 显式放弃指定持久化键挂起的待补偿操作与冲突记录，以便重新同步最新磁盘状态。
    public func clearPending(forKey key: String) {
        ffi.clearPendingForKey(key: key)
    }

    /// 仅移除 `hostingAssociations` 待写队列中属于指定远端地址的挂起操作与冲突记录，完整保留其他远端待写项。
    public func clearPendingAssociation(forRemote remoteURL: String) {
        ffi.clearPendingAssociationForRemote(remoteUrl: remoteURL)
    }

    // swiftformat:enable acronyms

    /// 当磁盘分桶可读时，仅清理 `hostingAssociations` 队列中实际冲突或已幂等落盘的操作，保留其他无冲突远端待写项。
    public func clearConflictedAssociations() {
        ffi.clearConflictedAssociations()
    }

    /// 放弃挂起的重置或清空操作，并从当前实际磁盘重新加载受影响分桶，避免取消后被后续常规写入延迟触发。
    public func cancelPendingClears() {
        ffi.cancelPendingClears()
    }

    /// 按重置（`keepingData = true`）或清空（`keepingData = false`）范围重试挂起清理，隔离无关分桶的挂起状态。
    @discardableResult
    public func retryPendingClears(keepingData: Bool) -> ClearRetryOutcome {
        switch ffi.retryPendingClears(keepingData: keepingData) {
        case .succeeded: .succeeded
        case .transientFailure: .transientFailure
        case .partiallyCompletedFailure: .partiallyCompletedFailure
        case .conflicted: .conflicted
        case .partiallyCompletedConflicted: .partiallyCompletedConflicted
        }
    }

    /// 返回目标清理范围内是否已存在因并发新数据而转为冲突态的挂起清理。
    public func hasConflictedPendingClear(keepingData: Bool) -> Bool {
        ffi.hasConflictedPendingClear(keepingData: keepingData)
    }

    /// 返回目标清理范围在挂起期间是否已实际删除或改动过磁盘文件。
    public func hasPartiallyCompletedPendingClear(keepingData: Bool) -> Bool {
        ffi.hasPartiallyCompletedPendingClear(keepingData: keepingData)
    }

    /// 清空全部非用户数据设置分桶，返回精确区分全部成功、完全未执行与部分完成的结构化结果。
    @discardableResult
    public func resetSettingsOutcome() -> ClearExecutionOutcome {
        switch ffi.resetSettingsOutcome() {
        case .succeeded: .succeeded
        case .failedNotStarted: .failedNotStarted
        case .failedPartiallyCompleted: .failedPartiallyCompleted
        }
    }

    /// 清空全部非用户数据设置分桶，完整保留全部跨平台用户数据与迁移标记。
    @discardableResult
    public func resetSettings() -> Bool {
        ffi.resetSettings()
    }

    /// 清空全部跨平台设置与用户数据分桶及归档 JSON 文件，返回精确区分全部成功、完全未执行与部分完成的结构化结果。
    @discardableResult
    public func clearAllOutcome() -> ClearExecutionOutcome {
        switch ffi.clearAllOutcome() {
        case .succeeded: .succeeded
        case .failedNotStarted: .failedNotStarted
        case .failedPartiallyCompleted: .failedPartiallyCompleted
        }
    }

    /// 清空全部跨平台设置与用户数据分桶及归档 JSON 文件，保留主题预设目录与迁移标记，并解绑旧源回退。
    @discardableResult
    public func clearAll() -> Bool {
        ffi.clearAll()
    }

    /// 通知观察者底层文件持久化存储已完成一次写操作（供 `SpookyDomain` 与 `SpookyServices` 直连 FFI 写路径调用）。
    package func notifyDidWrite() {
        let handler = writeObserver.withLock { $0 }
        handler?()
    }
}

// MARK: - PersistencePort Read Operations

extension FilePersistenceStore {
    /// 读取布尔值。
    public func bool(forKey key: String) -> Bool? {
        ffi.getBool(key: key)
    }

    /// 读取整数值。
    public func integer(forKey key: String) -> Int? {
        ffi.getInteger(key: key).map(Int.init)
    }

    /// 读取浮点数值。
    public func double(forKey key: String) -> Double? {
        ffi.getDouble(key: key)
    }

    /// 读取字符串值。
    public func string(forKey key: String) -> String? {
        ffi.getString(key: key)
    }

    /// 读取字符串数组。
    public func stringArray(forKey key: String) -> [String]? {
        ffi.getStringArray(key: key)
    }

    /// 读取原始二进制数据。
    public func data(forKey key: String) -> Data? {
        ffi.getData(key: key)
    }

    /// 读取日期值。
    public func date(forKey key: String) -> Date? {
        ffi.getDate(key: key).map(Date.init(timeIntervalSince1970:))
    }

    /// 读取字符串对数组。
    public func stringPairs(forKey key: String) -> [[String]]? {
        ffi.getStringPairs(key: key)
    }

    /// 读取字符串键字典。
    public func stringDictionary(forKey key: String) -> [String: String]? {
        ffi.getStringDictionary(key: key)
    }

    /// 读取字符串到整数的字典。
    public func integerDictionary(forKey key: String) -> [String: Int]? {
        ffi.getIntegerDictionary(key: key)?.mapValues(Int.init)
    }

    /// 读取字符串到浮点数的字典。
    public func doubleDictionary(forKey key: String) -> [String: Double]? {
        ffi.getDoubleDictionary(key: key)
    }

    /// 读取按字符串分组的嵌套数值字典。
    public func nestedDoubleDictionary(forKey key: String) -> [String: [String: Double]]? {
        ffi.getNestedDoubleDictionary(key: key)
    }

    /// 读取按字符串分组的嵌套字符串字典。
    public func nestedStringDictionary(forKey key: String) -> [String: [String: String]]? {
        ffi.getNestedStringDictionary(key: key)
    }
}

// MARK: - PersistencePort Write Operations

extension FilePersistenceStore {
    /// 写入布尔值。
    public func set(_ value: Bool, forKey key: String) {
        ffi.setBool(key: key, value: value)
        notifyDidWrite()
    }

    /// 写入整数值。
    public func set(_ value: Int, forKey key: String) {
        ffi.setInteger(key: key, value: Int64(value))
        notifyDidWrite()
    }

    /// 写入浮点数值。
    public func set(_ value: Double, forKey key: String) {
        ffi.setDouble(key: key, value: value)
        notifyDidWrite()
    }

    /// 写入字符串值。
    public func set(_ value: String, forKey key: String) {
        ffi.setString(key: key, value: value)
        notifyDidWrite()
    }

    /// 写入字符串数组。
    public func set(_ value: [String], forKey key: String) {
        ffi.setStringArray(key: key, value: value)
        notifyDidWrite()
    }

    /// 写入原始二进制数据。
    public func set(_ value: Data, forKey key: String) {
        ffi.setData(key: key, value: value)
        notifyDidWrite()
    }

    /// 写入日期值。
    public func set(_ value: Date, forKey key: String) {
        ffi.setDate(key: key, value: value.timeIntervalSince1970)
        notifyDidWrite()
    }

    /// 写入字符串对数组。
    public func set(_ value: [[String]], forKey key: String) {
        ffi.setStringPairs(key: key, value: value)
        notifyDidWrite()
    }

    /// 写入字符串键字典。
    public func set(_ value: [String: String], forKey key: String) {
        ffi.setStringDictionary(key: key, value: value)
        notifyDidWrite()
    }

    /// 写入字符串到整数的字典。
    public func set(_ value: [String: Int], forKey key: String) {
        ffi.setIntegerDictionary(key: key, value: value.mapValues(Int64.init))
        notifyDidWrite()
    }

    /// 写入字符串到浮点数的字典。
    public func set(_ value: [String: Double], forKey key: String) {
        ffi.setDoubleDictionary(key: key, value: value)
        notifyDidWrite()
    }

    /// 写入嵌套数值字典。
    public func set(_ value: [String: [String: Double]], forKey key: String) {
        ffi.setNestedDoubleDictionary(key: key, value: value)
        notifyDidWrite()
    }

    /// 写入嵌套字符串字典。
    public func set(_ value: [String: [String: String]], forKey key: String) {
        ffi.setNestedStringDictionary(key: key, value: value)
        notifyDidWrite()
    }

    /// 移除指定键。
    public func removeObject(forKey key: String) {
        ffi.removeObject(key: key)
        notifyDidWrite()
    }

    /// 在存储目录锁内原子更新字符串到整数字典中的单个条目。
    public func setIntegerDictionaryEntry(_ value: Int?, forEntry entryKey: String, inKey key: String) {
        ffi.setIntegerDictionaryEntry(key: key, entryKey: entryKey, value: value.map(Int64.init))
        notifyDidWrite()
    }
}
