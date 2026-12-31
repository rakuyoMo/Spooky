import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessDirectoryFileLoadTicket

/// 目录文件历史单文件加载票据。
public struct HeadlessDirectoryFileLoadTicket: Sendable {
    /// 底层 Rust 目录加载票据。
    package let ffi: FfiDirectoryFileLoadTicket

    /// 所属目录会话身份 UUID。
    public var identity: UUID {
        UUID(uuidString: ffi.identity()) ?? UUID()
    }

    /// 本次请求的唯一身份 UUID。
    public var requestID: UUID {
        // swiftformat:disable:next acronyms
        UUID(uuidString: ffi.requestId()) ?? UUID()
    }

    /// 目标文件路径。
    public var path: String {
        ffi.path()
    }

    /// 本次读取是否记入 Activity。
    public var records: Bool {
        ffi.records()
    }

    /// 包装底层票据。
    package init(ffi: FfiDirectoryFileLoadTicket) {
        self.ffi = ffi
    }

    /// 触发底层取消令牌。
    public func cancel() {
        ffi.cancel()
    }
}

// MARK: - HeadlessDirectoryFileLoadOutcome

/// 目录文件历史单文件补丁加载结果。
public struct HeadlessDirectoryFileLoadOutcome: Sendable, Equatable {
    /// 结果是否匹配当前身份与请求编号并写入状态机。
    public let applied: Bool

    /// 目标文件路径。
    public let path: String

    /// 发起读取时的请求身份 UUID。
    public let requestID: UUID

    /// 解析出的目标对象能力。
    public let target: FileHistoryTarget?

    /// 解析出的单文件补丁。
    public let diff: CommitDiff?

    /// 本次提交结束后是否从 `loadingPaths` 移除了该路径。
    public let loadingRemoved: Bool
}

// MARK: - HeadlessPreparedDirectoryFileLoad

/// 在后台读取完成的目录单文件加载不透明句柄。
public struct HeadlessPreparedDirectoryFileLoad: Sendable {
    /// 底层不透明句柄。
    package let ffi: FfiPreparedDirectoryFileLoad

    /// 包装底层不透明句柄。
    package init(ffi: FfiPreparedDirectoryFileLoad) {
        self.ffi = ffi
    }
}

// MARK: - HeadlessFileHistoryDirectorySnapshot

/// 目录文件历史只读状态快照。
public struct HeadlessFileHistoryDirectorySnapshot: Sendable, Equatable {
    /// 当前会话身份 UUID。
    public let identity: UUID

    /// 当前正在查看的提交（若有）。
    public let commit: HistoryCommit?

    /// 按 Git 输出顺序保留的全部文件变更。
    public let files: [CommitFileChange]

    /// 当前展开的文件路径集合。
    public let expandedPaths: Set<String>

    /// 正在加载中的文件路径集合。
    public let loadingPaths: Set<String>

    /// 当前处于失败状态的文件路径集合。
    public let failedPaths: Set<String>

    /// 每文件当前的请求身份映射。
    public let requests: [String: UUID]

    /// 延后可见读取是否记入 Activity。
    public let records: Bool
}

// MARK: - HeadlessFileHistoryDirectoryEngine

/// 目录文件历史无头状态机：薄桥接至 Rust ``FfiFileHistoryDirectoryEngine``。
@MainActor
public final class HeadlessFileHistoryDirectoryEngine {
    /// 底层 Rust 目录状态机。
    package let ffi: FfiFileHistoryDirectoryEngine

    /// 当前目录会话身份 UUID。
    public var identity: UUID {
        UUID(uuidString: ffi.identity()) ?? UUID()
    }

    /// 当前目录状态只读快照。
    public var snapshot: HeadlessFileHistoryDirectorySnapshot {
        Self.mapSnapshot(ffi.snapshot())
    }

    /// 全部已缓存的文件对象能力映射。
    public var targets: [String: FileHistoryTarget] {
        ffi.targets().mapValues(FileHistoryTarget.init(ffi:))
    }

    /// 创建独立的目录文件历史无头状态机。
    public init(
        persistence: any PersistencePort = InMemoryPersistence(),
        warningKilobytesOverride: Int? = nil
    ) {
        ffi = FfiFileHistoryDirectoryEngine(
            persistence: PersistencePortBridge(persistence: persistence),
            warningKilobytesOverride: warningKilobytesOverride.map(Int32.init)
        )
    }

    /// 使用既有 Rust 目录状态机构造无头封装。
    package init(ffi: FfiFileHistoryDirectoryEngine) {
        self.ffi = ffi
    }

    /// 更新持久化端口。
    public func setPersistence(_ persistence: any PersistencePort) {
        if let fileStore = persistence as? FilePersistenceStore {
            ffi.setFilePersistence(persistence: fileStore.ffi)
        } else {
            ffi.setPersistence(persistence: PersistencePortBridge(persistence: persistence))
        }
    }

    /// 设置或清除大 Diff 警告阈值覆盖值（KiB）。
    public func setWarningKilobytesOverride(_ threshold: Int?) {
        ffi.setWarningKilobytesOverride(threshold: threshold.map(Int32.init))
    }

    /// 更新展开的文件路径集合。
    public func setExpandedPaths(_ paths: Set<String>) {
        ffi.setExpandedPaths(paths: Array(paths))
    }

    /// 查询指定路径已缓存的对象能力（若有）。
    public func target(for path: String) -> FileHistoryTarget? {
        ffi.target(path: path).map(FileHistoryTarget.init(ffi:))
    }

    /// 查询指定路径已缓存的补丁（若有）。
    public func diff(for path: String) -> CommitDiff? {
        try? ffi.diff(path: path).map(CommitDiff.init(ffi:))
    }

    /// 打开一个提交的目录变更集并返回新身份 UUID。
    @discardableResult
    public func open(
        commit: HistoryCommit,
        files: [CommitFileChange],
        records: Bool
    ) -> UUID {
        let raw = ffi.open(
            commit: commit.ffiValue,
            files: files.map(\.ffiValue),
            records: records
        )

        return UUID(uuidString: raw) ?? UUID()
    }

    /// 记录文件行可见性变化，仅在身份匹配且可见时签发加载票据。
    public func setVisible(
        _ path: String,
        visible: Bool,
        identity: UUID,
        warningKilobytesOverride: Int? = nil
    ) -> HeadlessDirectoryFileLoadTicket? {
        ffi.setVisible(
            path: path,
            visible: visible,
            identity: identity.uuidString,
            warningKbOverride: warningKilobytesOverride.map(Int32.init)
        )
        .map(HeadlessDirectoryFileLoadTicket.init(ffi:))
    }

    /// 申请单文件补丁加载票据。
    public func beginLoad(
        _ path: String,
        showLarge: Bool = false,
        records: Bool = true,
        retry: Bool = false,
        warningKilobytesOverride: Int? = nil
    ) -> HeadlessDirectoryFileLoadTicket? {
        ffi.beginLoad(
            path: path,
            showLarge: showLarge,
            records: records,
            retry: retry,
            warningKbOverride: warningKilobytesOverride.map(Int32.init)
        )
        .map(HeadlessDirectoryFileLoadTicket.init(ffi:))
    }

    /// 在后台线程读取单文件对象能力与补丁，不持锁修改状态机。
    package func prepareLoadRead(
        runner: FfiGitRunner,
        ticket: HeadlessDirectoryFileLoadTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessPreparedDirectoryFileLoad {
        do {
            let raw = try await ffi.prepareLoadRead(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            return HeadlessPreparedDirectoryFileLoad(ffi: raw)
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步提交单文件对象能力与补丁读取结果。
    public func commitLoadRead(
        ticket: HeadlessDirectoryFileLoadTicket,
        prepared: HeadlessPreparedDirectoryFileLoad,
        cancelled: Bool
    ) throws -> HeadlessDirectoryFileLoadOutcome {
        do {
            let outcome = try ffi.commitLoadRead(
                ticket: ticket.ffi,
                prepared: prepared.ffi,
                cancelled: cancelled
            )

            // swiftformat:disable:next acronyms
            let requestID = UUID(uuidString: outcome.requestId) ?? ticket.requestID

            return HeadlessDirectoryFileLoadOutcome(
                applied: outcome.applied,
                path: outcome.path,
                requestID: requestID,
                target: outcome.target.map(FileHistoryTarget.init(ffi:)),
                diff: outcome.diff.map(CommitDiff.init(ffi:)),
                loadingRemoved: outcome.loadingRemoved
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 在主线程同步处理单文件读取失败或取消。
    public func failLoadRead(ticket: HeadlessDirectoryFileLoadTicket, cancelled: Bool) -> Bool {
        ffi.failLoadRead(ticket: ticket.ffi, cancelled: cancelled)
    }

    /// 按票据异步执行单文件对象能力与补丁加载。
    package func executeLoad(
        runner: FfiGitRunner,
        ticket: HeadlessDirectoryFileLoadTicket,
        cancelToken: FfiCancelToken
    ) async throws -> HeadlessDirectoryFileLoadOutcome {
        do {
            let outcome = try await ffi.executeLoad(
                runner: runner,
                ticket: ticket.ffi,
                cancelToken: cancelToken
            )

            // swiftformat:disable:next acronyms
            let requestID = UUID(uuidString: outcome.requestId) ?? ticket.requestID

            return HeadlessDirectoryFileLoadOutcome(
                applied: outcome.applied,
                path: outcome.path,
                requestID: requestID,
                target: outcome.target.map(FileHistoryTarget.init(ffi:)),
                diff: outcome.diff.map(CommitDiff.init(ffi:)),
                loadingRemoved: outcome.loadingRemoved
            )
        } catch {
            throw HistoryErrorMapping.mapHistoryError(error)
        }
    }

    /// 偏好变化后取消在途读取并为当前可见路径签发新票据。
    public func reloadDiffs(
        warningKilobytesOverride: Int? = nil
    ) -> [HeadlessDirectoryFileLoadTicket] {
        ffi.reloadDiffs(warningKbOverride: warningKilobytesOverride.map(Int32.init))
            .map(HeadlessDirectoryFileLoadTicket.init(ffi:))
    }

    /// 关闭目录详情并更换身份 UUID。
    @discardableResult
    public func close() -> UUID {
        UUID(uuidString: ffi.close()) ?? UUID()
    }
}

// MARK: - Private

extension HeadlessFileHistoryDirectoryEngine {
    /// 将 Rust 目录快照转换为无头 Swift 快照模型。
    private static func mapSnapshot(
        _ raw: FfiFileHistoryDirectorySnapshot
    ) -> HeadlessFileHistoryDirectorySnapshot {
        var requests: [String: UUID] = [:]

        for entry in raw.requests {
            // swiftformat:disable:next acronyms
            if let uuid = UUID(uuidString: entry.requestId) {
                requests[entry.path] = uuid
            }
        }

        return HeadlessFileHistoryDirectorySnapshot(
            identity: UUID(uuidString: raw.identity) ?? UUID(),
            commit: raw.commit.map(HistoryCommit.init(ffi:)),
            files: raw.files.map(CommitFileChange.init(ffi:)),
            expandedPaths: Set(raw.expandedPaths),
            loadingPaths: Set(raw.loadingPaths),
            failedPaths: Set(raw.failedPaths),
            requests: requests,
            records: raw.records
        )
    }
}
