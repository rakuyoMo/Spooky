import Foundation
import SpookyKit

// MARK: - ActivityRecord

/// 保存到本机的一条已结束记录：写入使用结构化 ``OperationDescriptor`` 与 ``ActivityStatus``，
/// 同时保留可选的 `legacyTitle` 只读兼容字段以展示升级前留存的旧归档。
struct ActivityRecord: Sendable {
    /// 记录的身份，也是文件名。
    let id: UUID

    /// 记录所在的页。
    let kind: ActivityKind

    /// Remote 记录连接的对象；较早保存、没有这一项的记录读回为 nil。
    let target: ActivityTarget?

    /// 带主机前缀的仓库身份。
    let repository: RepositoryLocation

    /// 结构化操作描述符；读取升级前旧归档时为 nil。
    let operation: OperationDescriptor?

    /// 兼容旧归档的纯文本操作名称；新记录写入时不依赖该字段。
    let legacyTitle: String?

    /// 开始时间。
    let started: Date

    /// 完成、失败、取消或已跳过的结构化状态。
    let status: ActivityStatus

    /// 整理后的标准输出。
    let stdout: Data

    /// 整理后的标准错误。
    let stderr: Data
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
    init(from decoder: any Decoder) throws {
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
    func encode(to encoder: any Encoder) throws {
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
struct ActivityArchive: Sendable {
    /// 保存记录的目录，第一次写入时创建。
    let directory: URL

    /// 一条记录的文件位置。
    func url(of id: UUID) -> URL {
        directory.appending(path: id.uuidString + ".json")
    }

    /// 写入一条记录。
    func save(_ record: ActivityRecord) {
        guard let data = try? JSONEncoder().encode(record) else {
            return
        }

        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try? data.write(to: url(of: record.id), options: .atomic)
    }

    /// 删掉一条记录的文件。
    func delete(_ id: UUID) {
        try? FileManager.default.removeItem(at: url(of: id))
    }

    /// 读回开始于 `cutoff` 之后的记录，按开始时间从新到旧排列；更早的记录连文件一起删掉。
    func load(since cutoff: Date) -> [ActivityRecord] {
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
