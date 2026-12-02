import Foundation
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

/// Remote 记录在本机的保存位置：每条记录一个 JSON 文件，以记录的 id 命名。
///
/// 写入、读取与删除失败都不提示；读不了的文件跳过。
public struct ActivityArchive: Sendable {
    /// 保存记录的目录，第一次写入时创建。
    public let directory: URL

    /// 创建活动归档存储。
    public init(directory: URL) {
        self.directory = directory
    }

    /// 一条记录的文件位置。
    public func url(of id: UUID) -> URL {
        directory.appending(path: id.uuidString + ".json")
    }

    /// 写入一条记录。
    public func save(_ record: ActivityRecord) {
        guard let data = try? JSONEncoder().encode(record) else {
            return
        }

        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try? data.write(to: url(of: record.id), options: .atomic)
    }

    /// 删掉一条记录的文件。
    public func delete(_ id: UUID) {
        try? FileManager.default.removeItem(at: url(of: id))
    }

    /// 读回开始于 `cutoff` 之后的记录，按开始时间从新到旧排列；更早的记录连文件一起删掉。
    public func load(since cutoff: Date) -> [ActivityRecord] {
        let files = (try? FileManager.default.contentsOfDirectory(at: directory, includingPropertiesForKeys: nil)) ?? []
        var records: [ActivityRecord] = []

        for file in files where file.pathExtension == "json" {
            guard
                let data = try? Data(contentsOf: file),
                let record = try? JSONDecoder().decode(ActivityRecord.self, from: data)
            else { continue }

            if record.started < cutoff {
                try? FileManager.default.removeItem(at: file)
                continue
            }

            records.append(record)
        }

        return records.sorted { $0.started > $1.started }
    }
}

// MARK: - ActivityInventory

/// Repository 页写增减计数的四类清单；每类按身份对齐，与上一次记录读取时的清单比较。
///
/// 清单的每一项是 “身份 → 比较值的摘要”：比较值里有远端与子模块的地址，可能带凭据，只留 SHA-256 摘要。
/// 以名字作为 JSON 对象的键保存到本机。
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
        crypto: any CryptoAndRandomPort
    ) -> [String: String] {
        var items: [String: String] = [:]

        for branch in snapshot.references where branch.isLocal {
            let counts = divergence[branch.id]

            items[branch.id] = fingerprint(
                [
                    branch.objectID,
                    branch.upstream,
                    counts.map { String($0.ahead) },
                    counts.map { String($0.behind) },
                ],
                crypto: crypto
            )
        }

        return items
    }

    /// 远端的清单：名字 → 它的全部设置与属于它的远端分支（含 `HEAD` 符号引用）的指向。
    package static func remotes(
        in snapshot: ReferenceSnapshot,
        crypto: any CryptoAndRandomPort
    ) -> [String: String] {
        var items: [String: String] = [:]

        for remote in snapshot.remotes {
            // 快照里的引用按名字排序，同样的远端分支总是得出同样的摘要
            let branches = snapshot.references
                .filter { $0.isRemote && snapshot.remote(for: $0) == remote }
                .flatMap { branch -> [String?] in [branch.id, branch.objectID, branch.symbolicTarget] }

            items[remote.name] = fingerprint([snapshot.remoteSettingsDigests[remote.name]] + branches, crypto: crypto)
        }

        return items
    }

    /// 储藏的清单：储藏提交的哈希 → 序号；再存一个或删掉一个使序号变化的，都算更新。
    package static func stashes(_ entries: [StashEntry], crypto: any CryptoAndRandomPort) -> [String: String] {
        Dictionary(
            entries.map { ($0.id, fingerprint([String($0.index)], crypto: crypto)) },
            uniquingKeysWith: { first, _ in first }
        )
    }

    /// 子模块的清单：路径 → 名字、两段设置、指针、检出的提交与状态、配置问题、是否要同步与工作区概况。
    package static func submodules(
        _ submodules: [Submodule],
        summaries: [String: SubmoduleSummary],
        crypto: any CryptoAndRandomPort
    ) -> [String: String] {
        var items: [String: String] = [:]

        for submodule in submodules {
            let settings = [submodule.shared, submodule.local].flatMap { settings in
                [
                    settings?.path,
                    settings?.url,
                    settings?.fetchRecurseSubmodules,
                    settings?.ignore,
                    settings?.update,
                ]
            }

            let summary = summaries[submodule.path].map { "\($0.changes) \($0.ahead) \($0.behind)" }

            items[submodule.path] = fingerprint(
                [
                    submodule.name,
                    submodule.pointer,
                    submodule.checkedOut,
                    "\(submodule.state)",
                    submodule.problem.map { "\($0)" },
                    String(submodule.needsSynchronizing),
                    summary,
                ] + settings,
                crypto: crypto
            )
        }

        return items
    }

    /// 一项的比较值：各部分依次计入 SHA-256，没有的部分也占一个位置。
    private static func fingerprint(_ parts: [String?], crypto: any CryptoAndRandomPort) -> String {
        var chunks: [Data] = []
        chunks.reserveCapacity(parts.count * 2)

        for part in parts {
            if let part {
                chunks.append(Data([1]))
                chunks.append(Data(part.utf8))
                chunks.append(Data([0]))
            } else {
                chunks.append(Data([0]))
            }
        }

        return crypto.sha256Hex(chunks)
    }
}

// MARK: - ActivityBaselineArchive

/// 读取增减计数的基准在本机的保存位置：每个仓库一个 JSON 文件，以仓库身份的 SHA-256 命名。
///
/// 基准不随书签删除，也不过期；写入与读取失败都不提示，没有文件或读不了时按没有基准算。
package struct ActivityBaselineArchive: Sendable {
    /// 一个仓库保存在本机的基准。
    private struct SavedBaseline: Codable {
        /// 带主机前缀的仓库身份；文件名只是它的摘要，读回时据此核对。
        let repository: RepositoryLocation

        /// 各类清单，每项是 “身份 → 比较值的摘要”。
        let inventories: [ActivityInventory: [String: String]]
    }

    /// 保存基准的目录，第一次写入时创建。
    package let directory: URL

    /// 摘要端口，用于将仓库位置哈希为文件名。
    package let crypto: any CryptoAndRandomPort

    /// 创建基准归档存储。
    package init(directory: URL, crypto: any CryptoAndRandomPort) {
        self.directory = directory
        self.crypto = crypto
    }

    /// 一个仓库的基准文件位置，文件名是带主机前缀的仓库身份的 SHA-256。
    package func url(of repository: RepositoryLocation) -> URL {
        let name = crypto.sha256Hex(Data(repository.displayPath.utf8))
        return directory.appending(path: name + ".json")
    }

    /// 写入一个仓库的全部基准，替换原来的文件。
    package func save(_ inventories: [ActivityInventory: [String: String]], of repository: RepositoryLocation) {
        let baseline = SavedBaseline(repository: repository, inventories: inventories)

        guard let data = try? JSONEncoder().encode(baseline) else {
            return
        }

        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)

        // 整个文件一次换上，退出时写到一半也不会留下残缺的文件
        try? data.write(to: url(of: repository), options: .atomic)
    }

    /// 读回一个仓库的全部基准；没有文件、读不了或文件里写的是别的仓库时为空。
    package func load(_ repository: RepositoryLocation) -> [ActivityInventory: [String: String]] {
        guard
            let data = try? Data(contentsOf: url(of: repository)),
            let baseline = try? JSONDecoder().decode(SavedBaseline.self, from: data),
            baseline.repository == repository
        else { return [:] }

        return baseline.inventories
    }
}
