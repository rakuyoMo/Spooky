import Foundation
import SpookyMacAdapters
import SpookyServices

// MARK: - Reads

extension RepositoryActivities {
    /// 把一次读取记进 Repository 页：读取结束时按操作描述符各插入一条已结束的记录，开始时刻是读取开始的时刻。
    ///
    /// - Parameters:
    ///   - operations: 各条记录的结构化操作描述符；一次读取同时读出几类内容时，按类各记一条。
    ///   - repository: 读取所属的仓库。
    ///   - records: 是否记录；自动刷新引起的读取不记。
    ///   - results: 成功时各条记录的结构化结果，与操作按位置对应；只在记录成功的读取时调用。
    ///   - read: 读取本身。
    /// - Returns: 读取的结果。
    func recordRead<Value>(
        _ operations: [OperationDescriptor],
        in repository: RepositoryLocation,
        records: Bool = true,
        results: (Value) async -> [ActivityLogNote?] = { _ in [] },
        _ read: () async throws -> Value
    ) async throws -> Value {
        guard records else {
            return try await read()
        }

        let started = Date()

        do {
            let value = try await read()

            // 取消读取的任务已不再使用这次的结果，按取消记
            guard !Task.isCancelled else {
                insertReads(operations, in: repository, started: started, status: .cancelled)
                return value
            }

            insertReads(
                operations,
                in: repository,
                started: started,
                status: .finished,
                results: await results(value)
            )

            return value
        } catch {
            let cancelled = Task.isCancelled
                || error is CancellationError
                || ((error as? GitError)?.isCancelled ?? false)

            guard !cancelled else {
                insertReads(operations, in: repository, started: started, status: .cancelled)
                throw error
            }

            // 日志记录结构化核心错误，由表现层按当前语言渲染原文
            let failure = CoreFailure(error: error, opening: false, location: repository)

            insertReads(
                operations,
                in: repository,
                started: started,
                status: .failed,
                failure: failure
            )

            throw error
        }
    }

    /// 与这个仓库这一类的基准比较，计算更新、新增与删除的个数，并把基准换成这次的清单。
    ///
    /// - Parameters:
    ///   - inventory: 清单的种类。
    ///   - items: 这次读到的清单，每项是 “身份 → 比较值的摘要”。
    ///   - repository: 清单所属的仓库；同一仓库的各窗口共用一份基准。
    /// - Returns: 更新、新增与删除的结构化计数。
    func changes(
        of inventory: ActivityInventory,
        items: [String: String],
        in repository: RepositoryLocation
    ) async -> ActivityChangeCounts {
        // 默认或命中 core 基准目录时直接委托 Rust ActivityEngine 计算与落盘
        if baselineArchive == nil || baselineArchive?.directory == core.baselineDirectory {
            return core.changes(of: inventory, items: items, in: repository)
        }

        // 外部注入自定义目录归档时沿用异步读取 + FFI ActivityBaselineArchive 落盘
        await loadBaselines(of: repository)

        let previous = baselines[repository]?[inventory] ?? [:]
        baselines[repository, default: [:]][inventory] = items
        saveBaselines(of: repository)

        let updated = items.count { identity, value in
            previous[identity].map { $0 != value } ?? false
        }

        let added = items.keys.count { previous[$0] == nil }
        let deleted = previous.keys.count { items[$0] == nil }

        return ActivityChangeCounts(updated: updated, added: added, deleted: deleted)
    }

    /// 还没有这个仓库的基准时，从本机读回；没有文件或读不了时按没有基准算。
    private func loadBaselines(of repository: RepositoryLocation) async {
        guard baselines[repository] == nil, let archive = baselineArchive else {
            return
        }

        // 读文件不占主线程
        let saved = await Task.detached { archive.load(repository) }.value

        // 读文件期间，同一仓库同时完成的读取可能已换上这次的基准，保留它们
        baselines[repository, default: [:]].merge(saved) { current, _ in current }
    }

    /// 在后台把这个仓库的全部基准写回本机。
    private func saveBaselines(of repository: RepositoryLocation) {
        guard let archive = baselineArchive, let inventories = baselines[repository] else {
            return
        }

        // 接在上一次写入之后执行，较早的基准不会盖掉较新的
        let previous = baselineWrite

        baselineWrite = Task.detached {
            await previous?.value
            archive.save(inventories, of: repository)
        }
    }

    /// 按操作描述符各插入一条已结束的读取记录。
    private func insertReads(
        _ operations: [OperationDescriptor],
        in repository: RepositoryLocation,
        started: Date,
        status: ActivityStatus,
        results: [ActivityLogNote?] = [],
        failure: CoreFailure? = nil
    ) {
        for (index, operation) in operations.enumerated() {
            let activity = RepositoryActivity(
                kind: .repository,
                repository: repository,
                operation: operation,
                started: started
            )

            let result = results.indices.contains(index) ? results[index] : nil

            activity.status = status

            // 成功时一条结构化结果就是日志，失败时日志是结构化核心错误
            if let result {
                activity.appendNote(result)
            }

            if let failure {
                activity.appendNote(.failure(failure), isError: true)
            }

            insert(activity)
            finish(activity)
        }
    }
}
