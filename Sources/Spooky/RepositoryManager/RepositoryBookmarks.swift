import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - RepositoryBookmarks

/// 仓库管理书签的 `@Observable` UI 桥接层：树维护、持久化与失效标记委托给无头 `BookmarkEngine`。
@MainActor
@Observable
final class RepositoryBookmarks {
    /// 书签树在偏好里的键。
    static let key = BookmarkEngine.key

    /// 最近一次清空最近打开列表的时间在偏好里的键。
    static let recentsClearedKey = BookmarkEngine.recentsClearedKey

    /// 底层无头书签引擎。
    @ObservationIgnored
    let core: BookmarkEngine

    /// 最外层的书签，按手动顺序排列。
    private(set) var items: [Bookmark]

    /// 最近一次清空最近打开列表的时间；在这之前打开的仓库不列入 `recentlyOpened`，书签与打开时间都保留。
    private(set) var recentsCleared: Date? = nil

    /// 最近一次检查或打开失败的仓库位置。
    private(set) var missing: Set<RepositoryLocation> = []

    /// 最近一次选中或打开时认出目录已不存在的服务器仓库，是 `missing` 的子集。
    private(set) var directoryGone: Set<RepositoryLocation> = []

    /// 存储只有名称、位置、顺序与打开时间，不含仓库内容或凭据。
    var persistence: any PersistencePort { core.persistence }

    /// 书签写操作返回持久化处置结果后的同步回调，供应用引擎刷新待保存状态。
    @ObservationIgnored
    var onPersistenceDisposition: (@MainActor (PersistenceDisposition) -> Void)? = nil

    /// 本机仓库的后台检查。
    @ObservationIgnored
    private var validationTask: Task<Void, Never>? = nil

    /// 从持久化端口创建或接管无头书签引擎。
    ///
    /// - Parameter persistence: 持久化端口，测试可注入内存实现或临时偏好域。
    convenience init(persistence: any PersistencePort) {
        self.init(core: BookmarkEngine(persistence: persistence))
    }

    /// 绑定一个无头书签引擎实例。
    ///
    /// - Parameter core: 无头书签引擎。
    init(core: BookmarkEngine) {
        self.core = core
        items = core.items
        recentsCleared = core.recentsCleared
        missing = core.missing
        directoryGone = core.directoryGone

        core.onChange = { [weak self] _ in
            self?.syncFromCore()
        }
    }

    /// 从持久化存储重新加载书签树与最近清空时间。
    func reload() {
        core.reload()
        syncFromCore()
    }

    /// 从底层引擎同步最新状态到 `@Observable` 属性。
    private func syncFromCore() {
        items = core.items
        recentsCleared = core.recentsCleared
        missing = core.missing
        directoryGone = core.directoryGone
    }
}

// MARK: - Queries

extension RepositoryBookmarks {
    /// 按树的先序排列的全部仓库书签。
    var repositories: [Bookmark] { core.repositories }

    /// 上次清空最近打开列表之后打开过的仓库书签，最近打开的在前。
    var recentlyOpened: [Bookmark] { core.recentlyOpened }

    /// 找到指定的书签。
    func bookmark(_ id: Bookmark.ID) -> Bookmark? {
        core.bookmark(id)
    }

    /// 指向某个仓库位置的书签。
    func bookmark(for location: RepositoryLocation) -> Bookmark? {
        core.bookmark(for: location)
    }

    /// 书签所在的文件夹；在最外层或找不到时为 nil。
    func parent(of id: Bookmark.ID) -> Bookmark.ID? {
        core.parent(of: id)
    }

    /// 仓库是否已失效。
    func isMissing(_ location: RepositoryLocation) -> Bool {
        core.isMissing(location)
    }

    /// 服务器上是否已没有这个仓库的目录。
    func isDirectoryGone(_ location: RepositoryLocation) -> Bool {
        core.isDirectoryGone(location)
    }
}

// MARK: - Recently Opened

extension RepositoryBookmarks {
    /// 清空最近打开列表：记下清空的时间并写入存储，书签与各自的打开时间都不变，之后打开的仓库照常进入列表。
    ///
    /// - Parameter date: 清空的时间。
    /// - Returns: 本次写入的持久化处置结果。
    @discardableResult
    func clearRecentlyOpened(at date: Date = Date()) -> PersistenceDisposition {
        let disposition = core.clearRecentlyOpened(at: date)
        onPersistenceDisposition?(disposition)
        return disposition
    }
}

// MARK: - Validity

extension RepositoryBookmarks {
    /// 标记打开或检查失败的仓库，书签仍保留供重试。
    ///
    /// - Parameters:
    ///   - location: 失败的仓库位置。
    ///   - directoryGone: 这次失败是否说明服务器上已没有仓库的目录；连不上服务器这类失败传 false。
    func markMissing(_ location: RepositoryLocation, directoryGone isGone: Bool = false) {
        core.markMissing(location, directoryGone: isGone)
    }

    /// 仓库重新可用时去掉失效标记。
    func markAvailable(_ location: RepositoryLocation) {
        core.markAvailable(location)
    }

    /// 检查本机仓库是否仍可打开；服务器仓库只在用户选中或打开时检查，不在后台批量连接。
    func validate(hosts: HostEngine = HostEngine()) {
        validationTask?.cancel()
        let locations = repositories.compactMap(\.location).filter { $0.host == nil }

        validationTask = Task { [weak self] in
            for location in locations {
                let available = await hosts.isLocalRepositoryAvailable(location)

                guard !Task.isCancelled else {
                    return
                }

                if available {
                    self?.markAvailable(location)
                } else {
                    self?.markMissing(location)
                }
            }
        }
    }

    /// 退出时停止后台检查；返回被取消的任务，调用方等待它回收子进程。
    func stopValidation() -> Task<Void, Never>? {
        let task = validationTask
        task?.cancel()
        validationTask = nil
        return task
    }
}
