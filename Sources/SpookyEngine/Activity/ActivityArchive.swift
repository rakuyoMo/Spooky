import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - ActivityRecord

/// 保存到本机的一条已结束记录：写入使用结构化 ``OperationDescriptor`` 与 ``ActivityStatus``，
/// 同时保留可选的 `legacyTitle` 只读兼容字段以展示升级前留存的旧归档。
public struct ActivityRecord: Sendable, Equatable {
    /// 记录的身份，也是文件名。
    public let id: UUID

    /// 记录所在的页。
    public let kind: ActivityKind

    /// Remote 记录连接的对象；较早保存、没有这一项的记录读回为 nil。
    public let target: ActivityTarget?

    /// 带主机前缀的仓库身份。
    public let repository: RepositoryLocation

    /// 结构化操作描述符；读取升级前旧归档时为 nil。
    public let operation: OperationDescriptor?

    /// 兼容旧归档的纯文本操作名称；新记录写入时不依赖该字段。
    public let legacyTitle: String?

    /// 开始时间。
    public let started: Date

    /// 完成、失败、取消或已跳过的结构化状态。
    public let status: ActivityStatus

    /// 整理后的标准输出。
    public let stdout: Data

    /// 整理后的标准错误。
    public let stderr: Data

    /// 创建可持久化的活动记录。
    public init(
        id: UUID,
        kind: ActivityKind,
        target: ActivityTarget?,
        repository: RepositoryLocation,
        operation: OperationDescriptor?,
        legacyTitle: String?,
        started: Date,
        status: ActivityStatus,
        stdout: Data,
        stderr: Data
    ) {
        self.id = id
        self.kind = kind
        self.target = target
        self.repository = repository
        self.operation = operation
        self.legacyTitle = legacyTitle
        self.started = started
        self.status = status
        self.stdout = stdout
        self.stderr = stderr
    }
}

// MARK: Codable

extension ActivityRecord: Codable {
    /// 序列化字段键；读取时同时兼容旧版的 `title` 与 `state` 键。
    private enum CodingKeys: String, CodingKey {
        case id
        case kind
        case target
        case repository
        case operation
        case legacyTitle
        case title
        case started
        case status
        case state
        case stdout
        case stderr
    }

    /// 反序列化记录：支持新版结构化字段，并兼容旧版 `title` 与 `state` 字符串键。
    public init(from decoder: any Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)

        id = try container.decode(UUID.self, forKey: .id)
        kind = try container.decode(ActivityKind.self, forKey: .kind)
        target = try container.decodeIfPresent(ActivityTarget.self, forKey: .target)
        repository = try container.decode(RepositoryLocation.self, forKey: .repository)
        operation = try container.decodeIfPresent(OperationDescriptor.self, forKey: .operation)

        legacyTitle = try container.decodeIfPresent(String.self, forKey: .legacyTitle)
            ?? container.decodeIfPresent(String.self, forKey: .title)

        started = try container.decode(Date.self, forKey: .started)

        status = try container.decodeIfPresent(ActivityStatus.self, forKey: .status)
            ?? container.decode(ActivityStatus.self, forKey: .state)

        stdout = try container.decode(Data.self, forKey: .stdout)
        stderr = try container.decode(Data.self, forKey: .stderr)
    }

    /// 写出结构化操作描述符与状态；仅在记录来自无描述符旧数据时保留 `legacyTitle`。
    public func encode(to encoder: any Encoder) throws {
        var container = encoder.container(keyedBy: CodingKeys.self)

        try container.encode(id, forKey: .id)
        try container.encode(kind, forKey: .kind)
        try container.encodeIfPresent(target, forKey: .target)
        try container.encode(repository, forKey: .repository)
        try container.encodeIfPresent(operation, forKey: .operation)

        if operation == nil {
            try container.encodeIfPresent(legacyTitle, forKey: .legacyTitle)
        }

        try container.encode(started, forKey: .started)
        try container.encode(status, forKey: .status)
        try container.encode(stdout, forKey: .stdout)
        try container.encode(stderr, forKey: .stderr)
    }
}

// MARK: - ActivityArchive

/// Remote 记录在本机的保存位置：薄转发至 Rust ``FfiActivityArchive``。
public struct ActivityArchive: Sendable {
    /// 保存记录的目录，第一次写入时创建。
    public let directory: URL

    /// 底层 Rust 归档句柄。
    private let ffi: FfiActivityArchive

    /// 创建活动归档存储。
    public init(directory: URL) {
        self.directory = directory
        ffi = FfiActivityArchive(directory: directory.path)
    }

    /// 一条记录的文件位置。
    public func url(of id: UUID) -> URL {
        URL(fileURLWithPath: ffi.filePath(id: id.uuidString))
    }

    /// 写入一条记录。
    public func save(_ record: ActivityRecord) {
        ffi.save(record: EngineFFI.toFFI(record))
    }

    /// 删掉一条记录的文件。
    public func delete(_ id: UUID) {
        ffi.delete(id: id.uuidString)
    }

    /// 读回开始于 `cutoff` 之后的记录，按开始时间从新到旧排列；更早的记录连文件一起删掉。
    public func load(since cutoff: Date) -> [ActivityRecord] {
        ffi.load(sinceCutoffUnixSecs: cutoff.timeIntervalSince1970).map(EngineFFI.fromFFI)
    }
}

// MARK: - ActivityInventory

/// Repository 页写增减计数的四类清单；委托 Rust 计算 SHA-256 比较摘要。
public enum ActivityInventory: String, Codable, CodingKeyRepresentable, Sendable {
    /// 本地分支；远端分支的变化算在所属的远端上。
    case branches

    /// 远端。
    case remotes

    /// 储藏。
    case stashes

    /// 子模块。
    case submodules

    /// 本地分支的清单：完整引用名 → 顶端、上游与相对上游的领先落后数。
    package static func branches(
        in snapshot: ReferenceSnapshot,
        divergence: [String: ReferenceDivergence],
        crypto _: (any CryptoAndRandomPort)? = nil
    ) -> [String: String] {
        ffiActivityBranchesInventory(
            references: snapshot.references.map(EngineFFI.toFFI),
            divergence: divergence.mapValues {
                FfiReferenceDivergence(ahead: Int64($0.ahead), behind: Int64($0.behind))
            }
        )
    }

    /// 远端的清单：名字 → 它的全部设置与属于它的远端分支（含 `HEAD` 符号引用）的指向。
    package static func remotes(
        in snapshot: ReferenceSnapshot,
        crypto _: (any CryptoAndRandomPort)? = nil
    ) -> [String: String] {
        ffiActivityRemotesInventory(
            references: snapshot.references.map(EngineFFI.toFFI),
            remotes: snapshot.remotes.map(\.name),
            remoteSettingsDigests: snapshot.remoteSettingsDigests
        )
    }

    /// 储藏的清单：储藏提交的哈希 → 序号；再存一个或删掉一个使序号变化的，都算更新。
    package static func stashes(
        _ entries: [StashEntry],
        crypto _: (any CryptoAndRandomPort)? = nil
    ) -> [String: String] {
        ffiActivityStashesInventory(entries: entries.map(EngineFFI.toFFI))
    }

    /// 子模块的清单：路径 → 名字、两段设置、指针、检出的提交与状态、配置问题、是否要同步与工作区概况。
    package static func submodules(
        _ submodules: [Submodule],
        summaries: [String: SubmoduleSummary],
        crypto _: (any CryptoAndRandomPort)? = nil
    ) -> [String: String] {
        ffiActivitySubmodulesInventory(
            submodules: submodules.map(EngineFFI.toFFI),
            summaries: summaries.mapValues(EngineFFI.toFFI)
        )
    }
}

// MARK: - ActivityBaselineArchive

/// 读取增减计数的基准在本机的保存位置：薄转发至 Rust ``FfiActivityBaselineArchive``。
package struct ActivityBaselineArchive: Sendable {
    /// 保存基准的目录，第一次写入时创建。
    package let directory: URL

    /// 底层 Rust 基准归档句柄。
    private let ffi: FfiActivityBaselineArchive

    /// 创建基准归档存储。
    ///
    /// - Parameters:
    ///   - directory: 保存基准的目录。
    ///   - crypto: 保留用于接口兼容的可选摘要端口参数，底层由 Rust 统一计算 SHA-256。
    package init(directory: URL, crypto _: (any CryptoAndRandomPort)? = nil) {
        self.directory = directory
        ffi = FfiActivityBaselineArchive(directory: directory.path)
    }

    /// 一个仓库的基准文件位置，文件名是带主机前缀的仓库身份的 SHA-256。
    package func url(of repository: RepositoryLocation) -> URL {
        URL(fileURLWithPath: ffi.filePath(repository: EngineFFI.toFFI(repository)))
    }

    /// 写入一个仓库的全部基准，替换原来的文件。
    package func save(_ inventories: [ActivityInventory: [String: String]], of repository: RepositoryLocation) {
        var converted: [FfiActivityInventory: [String: String]] = [:]

        for (kind, items) in inventories {
            converted[EngineFFI.toFFI(kind)] = items
        }

        ffi.save(inventories: converted, repository: EngineFFI.toFFI(repository))
    }

    /// 读回一个仓库的全部基准；没有文件、读不了或文件里写的是别的仓库时为空。
    package func load(_ repository: RepositoryLocation) -> [ActivityInventory: [String: String]] {
        let loaded = ffi.load(repository: EngineFFI.toFFI(repository))
        var result: [ActivityInventory: [String: String]] = [:]

        for (kind, items) in loaded {
            result[EngineFFI.fromFFI(kind)] = items
        }

        return result
    }
}
