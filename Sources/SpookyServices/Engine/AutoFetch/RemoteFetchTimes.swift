import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RemoteFetchTimes

/// 各远端上次获取的时刻：薄转发至 Rust ``ffiRemoteFetchTimes*`` 函数。
@MainActor
public enum RemoteFetchTimes {
    /// 持久化键名；值按仓库的显示路径、再按远端名记 Unix 秒。
    public static let key = EngineSettingsKey.remoteLastFetch

    /// 这个远端上次获取的时刻；从没获取过时为 nil。
    public static func lastFetch(
        of remote: String,
        in repository: RepositoryLocation,
        persistence: any PersistencePort
    ) -> Date? {
        let timestamp =
            if let fileStore = persistence as? FilePersistenceStore {
                ffiRemoteFetchTimesLastFetchInFile(
                    remote: remote,
                    repository: EngineFFI.toFFI(repository),
                    persistence: fileStore.ffi
                )
            } else {
                ffiRemoteFetchTimesLastFetch(
                    remote: remote,
                    repository: EngineFFI.toFFI(repository),
                    persistence: PersistencePortBridge(persistence: persistence)
                )
            }

        return timestamp.map(Date.init(timeIntervalSince1970:))
    }

    /// 记下这个远端开始获取的时刻。
    public static func record(
        _ remote: String,
        in repository: RepositoryLocation,
        at date: Date,
        persistence: any PersistencePort
    ) {
        if let fileStore = persistence as? FilePersistenceStore {
            ffiRemoteFetchTimesRecordInFile(
                remote: remote,
                repository: EngineFFI.toFFI(repository),
                atUnixSecs: date.timeIntervalSince1970,
                persistence: fileStore.ffi
            )
            fileStore.notifyDidWrite()
        } else {
            ffiRemoteFetchTimesRecord(
                remote: remote,
                repository: EngineFFI.toFFI(repository),
                atUnixSecs: date.timeIntervalSince1970,
                persistence: PersistencePortBridge(persistence: persistence)
            )
        }
    }

    /// 筛出本次检查已到期的远端名单。
    ///
    /// - Parameters:
    ///   - remotes: 仓库当前配置的全部远端名。
    ///   - repository: 所属仓库位置。
    ///   - now: 当前时刻。
    ///   - interval: 自动获取间隔（秒）。
    ///   - ignoreInterval: 进入仓库视图时忽略上次获取间隔。
    ///   - persistence: 持久化端口。
    public static func dueRemotes(
        among remotes: [String],
        in repository: RepositoryLocation,
        at now: Date,
        interval: Int,
        ignoreInterval: Bool,
        persistence: any PersistencePort
    ) -> [String] {
        if let fileStore = persistence as? FilePersistenceStore {
            return ffiRemoteFetchTimesDueRemotesInFile(
                remotes: remotes,
                repository: EngineFFI.toFFI(repository),
                nowUnixSecs: now.timeIntervalSince1970,
                intervalSecs: Int64(interval),
                ignoreInterval: ignoreInterval,
                persistence: fileStore.ffi
            )
        }

        return ffiRemoteFetchTimesDueRemotes(
            remotes: remotes,
            repository: EngineFFI.toFFI(repository),
            nowUnixSecs: now.timeIntervalSince1970,
            intervalSecs: Int64(interval),
            ignoreInterval: ignoreInterval,
            persistence: PersistencePortBridge(persistence: persistence)
        )
    }
}
