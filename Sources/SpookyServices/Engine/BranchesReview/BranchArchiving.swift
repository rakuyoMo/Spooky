import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - BranchArchiving

/// 归档建议与自动归档的规则：薄转发至 Rust ``ffiBranchArchiving*`` 函数。
public enum BranchArchiving {
    /// 记录各仓库上次检查自动归档的时刻，键是仓库的显示路径，值是 Unix 秒。
    public static let lastCheckKey = "autoArchiveLastCheck"

    /// 自动归档的间隔：一天一次。
    public static let interval: TimeInterval = 24 * 60 * 60

    /// 建议归档的本地分支：请求已在托管服务上合并或陈旧，且不是基准分支、置顶或已归档的分支；当前检出的分支同样可以建议。
    public static func candidates(
        in snapshot: ReferenceSnapshot,
        conditions: [String: BranchCondition],
        staleMonths: Int,
        automatic: Bool,
        mergedOnServer: Set<String> = [],
        now: Date = Date()
    ) -> [RepositoryReference] {
        let converted = ffiBranchArchivingCandidates(
            references: snapshot.references.map(EngineFFI.toFFI),
            metadata: snapshot.metadata.mapValues(EngineFFI.toFFI),
            conditions: conditions.values.map(EngineFFI.toFFI),
            staleMonths: Int64(staleMonths),
            automatic: automatic,
            mergedOnServer: Array(mergedOnServer),
            nowUnixSecs: now.timeIntervalSince1970
        )

        return converted.map(EngineFFI.fromFFI)
    }

    /// 距上次检查已满一天，该再检查一次自动归档。
    public static func isDue(
        for repository: RepositoryLocation,
        persistence: any PersistencePort,
        now: Date = Date()
    ) -> Bool {
        if let fileStore = persistence as? FilePersistenceStore {
            return ffiBranchArchivingIsDueInFile(
                repository: EngineFFI.toFFI(repository),
                persistence: fileStore.ffi,
                nowUnixSecs: now.timeIntervalSince1970
            )
        }

        return ffiBranchArchivingIsDue(
            repository: EngineFFI.toFFI(repository),
            persistence: PersistencePortBridge(persistence: persistence),
            nowUnixSecs: now.timeIntervalSince1970
        )
    }

    /// 记下这次检查的时刻；无论是否归档、用户是否确认，都等一天后再检查。
    public static func recordCheck(
        for repository: RepositoryLocation,
        persistence: any PersistencePort,
        now: Date = Date()
    ) {
        if let fileStore = persistence as? FilePersistenceStore {
            ffiBranchArchivingRecordCheckInFile(
                repository: EngineFFI.toFFI(repository),
                persistence: fileStore.ffi,
                nowUnixSecs: now.timeIntervalSince1970
            )
            fileStore.notifyDidWrite()
        } else {
            ffiBranchArchivingRecordCheck(
                repository: EngineFFI.toFFI(repository),
                persistence: PersistencePortBridge(persistence: persistence),
                nowUnixSecs: now.timeIntervalSince1970
            )
        }
    }
}
