import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - RepositoryMountState

/// 服务器仓库与仓库目录以外的工作树在这台 Mac 上的位置：仓库目录按本机位置的方式确定，其余目录自动查找；结果只在本次运行里保留。
///
/// 自动查找与 SMB 挂载在已挂载的卷里找仓库目录；sshfs 挂载与指定文件夹的位置就是那个文件夹。
/// 工作树清单读到新的目录、重新连上 B，以及这台 Mac 挂载或卸载卷时在后台查找。
@MainActor
@Observable
final class RepositoryMountState {
    /// 一个 B 上目录的查找结果。
    enum Lookup: Equatable {
        /// 正在查找。
        case searching

        /// 找到并核对过的本机位置。
        case found(RemoteMount)

        /// 这台 Mac 没有挂载这个目录。
        case notMounted
    }

    /// 仓库目录现在的本机位置，或拿不到它的原因。
    enum Status: Equatable {
        /// 已知本机位置且这个路径在。
        case available(URL)

        /// 还没有查找结果：还没连上 B，或还没开始查找。
        case unknown

        /// 正在查找。
        case searching

        /// Spooky 正在挂载。
        case mounting

        /// 没有挂载。
        case notMounted

        /// Spooky 上次挂载失败。
        case failed(LocalLocationFailure)

        /// 指定的文件夹不在。
        case folderMissing(URL)
    }

    /// 跨平台无头本机位置状态机。
    @ObservationIgnored
    let core = HeadlessMountStateEngine()

    /// 按 B 上的目录记下的查找结果；还没开始查找的目录，以及本机位置带文件夹时的仓库目录不在其中。
    private(set) var lookups: [String: Lookup] = [:]

    /// 打开的服务器仓库；没有打开时为 nil。
    private(set) var repository: RepositoryLocation? = nil

    /// 仓库目录的本机位置。
    private(set) var location = ServerLocalLocation.automatic

    /// 方式带的文件夹现在能不能用：指定的文件夹在，或 sshfs 挂载到的文件夹正挂着；其余方式为 false。
    private(set) var isFolderAvailable = false

    /// Spooky 正在挂载仓库目录。
    private(set) var isMounting = false

    /// Spooky 上次挂载仓库目录失败的原因；再次挂载或改换本机位置时清除。
    private(set) var failure: LocalLocationFailure? = nil

    /// 无头状态机修订号，供计算属性建立 `@Observable` 追踪。
    var engineRevision = 0

    /// 检测与执行挂载；测试换成不做真实挂载的实现。
    @ObservationIgnored
    var mounter: RemoteMounter

    /// 用户主动挂载时的口令处理器。
    let callbackHandler: RemoteCallbackHandler?

    /// 按主机别名建出查找器；测试换成用临时目录代替挂载卷的。
    @ObservationIgnored
    var makeLocator: @Sendable (String) -> RemoteMountLocator = { RemoteMountLocator(host: $0) }

    /// 记本机位置的持久化端口；测试可注入内存态实现。
    @ObservationIgnored
    var persistence: any PersistencePort

    /// 卷挂载与卸载通知观察端口。
    @ObservationIgnored
    private let volumeObserver: any VolumeObserverPort

    /// 当前有效的卷变化监听令牌。
    @ObservationIgnored
    private var volumeToken: (any VolumeObserverToken)? = nil

    /// 进行中的挂载；Show in Finder 与后台挂载等它的结果。
    @ObservationIgnored
    var mountTask: Task<Void, Never>? = nil

    /// 打开仓库后还没做过的后台挂载：方式是 SMB 或 sshfs 挂载时，连上 B 后挂载一次。
    var backgroundMountPending: Bool {
        get { core.backgroundMountPending }
        set {
            if !newValue {
                core.clearBackgroundMountPending()
            }
        }
    }

    /// 最近一次查找所在的主机与执行器，卷变化与重新连上 B 时用它重新查找。
    @ObservationIgnored
    private(set) var source: (host: String, runner: GitRunner)? = nil

    /// 各目录最近一次查找的标识与任务；同一目录重新查找后，先前那次的结果不再采用。
    @ObservationIgnored
    var searches: [String: (id: UUID, task: Task<Void, Never>)] = [:]

    /// 仓库目录的本机位置或拿不到它的原因。
    var status: Status {
        _ = engineRevision

        switch core.status {
        case .available(let url):
            return .available(url)

        case .unknown:
            return .unknown

        case .searching:
            return .searching

        case .mounting:
            return .mounting

        case .notMounted:
            return .notMounted

        case .failed(let record):
            return .failed(LocalLocationFailure(reasonKind: record.reasonKind, output: record.output))

        case .folderMissing(let url):
            return .folderMissing(url)
        }
    }

    /// 挂载使用本引擎的 Git 与 SSH 配置、持久化端口及卷变化观察端口。
    init(
        transport: TransportRuntime = TransportRuntime(),
        persistence: any PersistencePort = UserDefaultsPersistence(),
        volumeObserver: any VolumeObserverPort = WorkspaceVolumeObserver(),
        callbackHandler: RemoteCallbackHandler? = nil
    ) {
        mounter = .live(transport: transport)
        self.persistence = persistence
        self.volumeObserver = volumeObserver
        self.callbackHandler = callbackHandler
    }

    /// 窗口关闭时移除卷变化的通知。
    isolated deinit {
        stopObserving()
    }

    /// 本机文件夹是不是一个卷的根，也就是正挂着；在后台取。
    ///
    /// - Parameter folder: 本机文件夹。
    nonisolated static func isVolumeRoot(_ folder: URL) async -> Bool {
        await Task.detached {
            var folder = folder

            // 先清掉缓存：同一个 URL 在挂载之前取过卷信息时，之后再取仍是旧值
            folder.removeAllCachedResourceValues()
            let volume = try? folder.resourceValues(forKeys: [.volumeURLKey]).volume

            return volume?.standardizedFileURL.path == folder.resolvingSymlinksInPath().standardizedFileURL.path
        }.value
    }

    /// 本机的这个目录现在在不在；在后台取。
    ///
    /// - Parameter url: 本机目录。
    nonisolated static func directoryExists(_ url: URL) async -> Bool {
        await Task.detached {
            var isDirectory: ObjCBool = false

            return FileManager.default.fileExists(atPath: url.path, isDirectory: &isDirectory)
                && isDirectory.boolValue
        }.value
    }

    /// 读入打开的服务器仓库记下的本机位置。
    ///
    /// - Parameters:
    ///   - location: 本机位置。
    ///   - repository: 打开的服务器仓库。
    ///   - mountsInBackground: 打开仓库时为 true：方式是 SMB 或 sshfs 挂载时，连上 B 后在后台挂载一次。
    func load(_ location: ServerLocalLocation, for repository: RepositoryLocation, mountsInBackground: Bool) {
        let probe = core.load(location, for: repository, mountsInBackground: mountsInBackground)

        if location.folder != nil {
            lookups.removeValue(forKey: repository.path)
            searches[repository.path] = nil
            startObserving()
        }

        syncScalarStateFromCore()

        if let probe {
            executeFolderProbe(probe)
        }
    }

    /// 改换仓库目录的本机位置：上次挂载失败的原因清除；带文件夹时仓库目录先前与进行中的自动查找结果不再采用，并查看文件夹能不能用。
    ///
    /// 只改这次运行里的状态；记进偏好由调用方负责。
    ///
    /// - Parameter location: 新的本机位置。
    func apply(_ location: ServerLocalLocation) {
        let probe = core.apply(location)

        if let path = core.repository?.path, location.folder != nil {
            lookups.removeValue(forKey: path)
            searches[path] = nil
            startObserving()
        }

        syncScalarStateFromCore()

        if let probe {
            executeFolderProbe(probe)
        }
    }

    /// 在后台查找这些 B 上的目录，并开始观察卷的变化。
    ///
    /// - Parameters:
    ///   - paths: B 上带 `.git` 的目录。
    ///   - host: 主机别名。
    ///   - runner: 仓库的执行器，核对用的标记文件经它写进 B 的 Git 目录。
    ///   - refreshes: 为 true 时已有结果的目录也重新查找；否则只查还没有结果的。本机位置带文件夹时仓库目录不查找。
    func locate(_ paths: [String], host: String, runner: GitRunner, refreshes: Bool) {
        source = (host, runner)
        startObserving()

        let plans = core.planLocate(paths: paths, refreshes: refreshes)

        if !plans.isEmpty {
            for plan in plans {
                lookups[plan.remotePath] = .searching
            }

            engineRevision &+= 1
        }

        runLocatePlans(plans, host: host, runner: runner)
    }

    /// 重新连上 B 后，之前记为没有挂载的目录重新查找一次，不论本机位置是哪种方式。
    func relocateUnmounted() {
        guard let source else {
            return
        }

        let plans = core.planRelocateUnmounted()

        guard !plans.isEmpty else {
            return
        }

        for plan in plans {
            lookups[plan.remotePath] = .searching
        }

        engineRevision &+= 1
        runLocatePlans(plans, host: source.host, runner: source.runner)
    }

    /// 等这个目录进行中的查找结束；等待期间卷有变化、换成了新的一次查找时，等到最后一次结束。没有进行中的查找时立即返回。
    ///
    /// - Parameter path: B 上的目录。
    func waitForSearch(of path: String) async {
        while lookups[path] == .searching, let task = searches[path]?.task {
            await task.value
        }
    }

    /// 服务器上仓库目录在这台 Mac 上的位置；拿不到时为 nil。
    func repositoryMount() -> RemoteMount? {
        _ = engineRevision
        return core.repositoryMount.map {
            RemoteMount(remotePath: $0.remotePath, localURL: $0.localURL)
        }
    }

    /// 关闭仓库时清除全部结果，停止观察卷的变化；进行中的查找与挂载照常结束，结果不再采用。
    func reset() {
        core.reset()
        mountTask = nil
        searches = [:]
        source = nil
        stopObserving()
        lookups = [:]
        syncScalarStateFromCore()
    }

    /// 记下仓库目录查找或挂载后找到的位置。
    ///
    /// - Parameter mount: 找到并核对过的位置。
    func record(_ mount: RemoteMount) {
        searches[mount.remotePath] = nil
        core.recordFound(remotePath: mount.remotePath, localPath: mount.localURL.path)
        lookups[mount.remotePath] = .found(mount)
        engineRevision &+= 1
    }

    /// 开始观察这台 Mac 挂载与卸载卷；已在观察时什么也不做。
    func startObserving() {
        guard volumeToken == nil else {
            return
        }

        volumeToken = volumeObserver.observeVolumeChanges { [weak self] in
            self?.volumesChanged()
        }
    }

    /// 同步无头本机位置全部状态（含全表 `lookups`）到 `@Observable` 属性。
    func syncFromCore() {
        let nextLookups = core.lookups.mapValues(Self.convertLookup)

        if lookups != nextLookups {
            lookups = nextLookups
        }

        syncScalarStateFromCore()
    }

    /// 清除指定远端路径的本地查找结果与在途搜索句柄。
    func clearLookup(for path: String) {
        lookups.removeValue(forKey: path)
        searches[path] = nil
    }

    /// 仅同步无头本机位置标量状态到 `@Observable` 属性，避免全表拷贝 `lookups`。
    func syncScalarStateFromCore() {
        let nextRepository = core.repository

        if repository != nextRepository {
            repository = nextRepository
        }

        let nextLocation = core.location

        if location != nextLocation {
            location = nextLocation
        }

        let nextAvailable = core.isFolderAvailable

        if isFolderAvailable != nextAvailable {
            isFolderAvailable = nextAvailable
        }

        let nextMounting = core.isMounting

        if isMounting != nextMounting {
            isMounting = nextMounting
        }

        let nextFailure = core.failure.map {
            LocalLocationFailure(reasonKind: $0.reasonKind, output: $0.output)
        }

        if failure != nextFailure {
            failure = nextFailure
        }

        engineRevision &+= 1
    }

    /// 异步执行无头状态机下发的文件夹可用性探测指令。
    func executeFolderProbe(_ probe: HeadlessFolderProbeCommand) {
        Task { [weak self] in
            let available =
                switch probe.kind {
                case .directoryExists: await Self.directoryExists(probe.folder)
                case .isVolumeRoot: await Self.isVolumeRoot(probe.folder)
                }

            guard let self else { return }

            if core.completeFolderProbe(token: probe.token, available: available) {
                syncScalarStateFromCore()
            }
        }
    }
}

// MARK: - Private

extension RepositoryMountState {
    /// 将无头查找结果转为本机状态枚举。
    private static func convertLookup(_ lookup: HeadlessMountLookup) -> Lookup {
        switch lookup {
        case .searching:
            .searching

        case .found(let mount):
            .found(RemoteMount(remotePath: mount.remotePath, localURL: mount.localURL))

        case .notMounted:
            .notMounted
        }
    }

    /// 并发执行无头状态机生成的单目录挂载查找计划。
    private func runLocatePlans(_ plans: [HeadlessLocateTaskPlan], host: String, runner: GitRunner) {
        guard !plans.isEmpty else {
            return
        }

        let locator = makeLocator(host)

        for plan in plans {
            let id = UUID()
            let path = plan.remotePath
            let token = plan.token

            let task = Task { [weak self] in
                let mount = await locator.locate(path, runner: runner)

                guard let self, searches[path]?.id == id else { return }

                if
                    core.completeLocate(
                        path: path,
                        token: token,
                        foundLocalPath: mount?.localURL.path
                    )
                {
                    lookups[path] = mount.map(Lookup.found) ?? .notMounted
                    engineRevision &+= 1
                }
            }

            searches[path] = (id, task)
        }
    }

    /// 停止观察卷的变化。
    private func stopObserving() {
        volumeToken?.stop()
        volumeToken = nil
    }

    /// 卷有变化时，重新查看方式带的文件夹，已经查过的目录全部重新查找。
    private func volumesChanged() {
        let plan = core.planVolumesChanged()

        if !plan.locatePlans.isEmpty {
            for locatePlan in plan.locatePlans {
                lookups[locatePlan.remotePath] = .searching
            }
        }

        syncScalarStateFromCore()

        if let probe = plan.folderProbe {
            executeFolderProbe(probe)
        }

        if let source {
            runLocatePlans(plan.locatePlans, host: source.host, runner: source.runner)
        }
    }
}
