import Foundation
import SpookyDomain

// MARK: - RemoteFetchTimes

/// 各远端上次获取的时刻，跨重启保留：自动获取据此逐个判断远端是否到期。
///
/// 记的是获取尝试：手动与自动、成功与失败的获取在开始获取这个远端时都会更新。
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
        let times = persistence.nestedDoubleDictionary(forKey: key)?[repository.displayPath]
        return times?[remote].map(Date.init(timeIntervalSince1970:))
    }

    /// 记下这个远端开始获取的时刻。
    public static func record(
        _ remote: String,
        in repository: RepositoryLocation,
        at date: Date,
        persistence: any PersistencePort
    ) {
        var all = persistence.nestedDoubleDictionary(forKey: key) ?? [:]
        var times = all[repository.displayPath] ?? [:]

        times[remote] = date.timeIntervalSince1970
        all[repository.displayPath] = times
        persistence.set(all, forKey: key)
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
        guard !ignoreInterval else {
            return remotes
        }

        return remotes.filter { remote in
            guard let last = lastFetch(of: remote, in: repository, persistence: persistence) else {
                return true
            }

            return now.timeIntervalSince(last) >= TimeInterval(interval)
        }
    }
}
