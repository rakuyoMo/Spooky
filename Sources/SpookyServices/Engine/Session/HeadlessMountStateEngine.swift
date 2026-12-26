import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessMountStateEngine

/// 服务器仓库与外部工作树本机位置无头状态机：薄桥接至 Rust ``FfiMountStateEngine``。
@MainActor
public final class HeadlessMountStateEngine {
    /// 底层 Rust 本机位置状态机。
    package let ffi: FfiMountStateEngine

    /// 当前打开的仓库位置。
    public var repository: RepositoryLocation? {
        ffi.repository().map(EngineFFI.fromFFI)
    }

    /// 当前本机位置配置。
    public var location: ServerLocalLocation {
        ServerLocalLocation(ffi: ffi.location())
    }

    /// 所有已查目录的查找结果映射拷贝。
    public var lookups: [String: HeadlessMountLookup] {
        ffi.lookups().mapValues(EngineFFI.fromFFI)
    }

    /// 方式携带的文件夹当前是否可用。
    public var isFolderAvailable: Bool {
        ffi.isFolderAvailable()
    }

    /// 当前是否正在挂载仓库目录。
    public var isMounting: Bool {
        ffi.isMounting()
    }

    /// 最近一次挂载失败记录。
    public var failure: HeadlessLocalLocationFailureRecord? {
        ffi.failure().map(EngineFFI.fromFFI)
    }

    /// 是否已建立过查找源。
    public var hasSource: Bool {
        ffi.hasSource()
    }

    /// 是否已开启卷变化监听。
    public var isObservingVolumes: Bool {
        ffi.isObservingVolumes()
    }

    /// 当前开仓周期是否仍有未消费的后台静默挂载标记。
    public var backgroundMountPending: Bool {
        ffi.backgroundMountPending()
    }

    /// 仓库目录当前的本机可用状态。
    public var status: HeadlessMountStatus {
        EngineFFI.fromFFI(ffi.status())
    }

    /// 仓库目录当前对应的本机挂载映射。
    public var repositoryMount: HeadlessRemoteMount? {
        ffi.repositoryMount().map {
            HeadlessRemoteMount(remotePath: $0.remotePath, localPath: $0.localPath)
        }
    }

    /// 创建初始未打开仓库的本机位置状态机。
    public init() {
        ffi = FfiMountStateEngine()
    }

    /// 返回仓库目录不能直接在文件管理器中显示的结构化原因。
    public func unavailableIssue(abbreviatedFolder: String?) -> RevealFinderIssue? {
        ffi.unavailableIssue(abbreviatedFolder: abbreviatedFolder).map(EngineFFI.fromFFI)
    }

    /// 返回工作树不能直接在文件管理器中显示的结构化原因。
    public func worktreeUnavailableIssue(
        worktree: Worktree,
        abbreviatedFolder: String?
    ) -> RevealFinderIssue? {
        ffi.worktreeUnavailableIssue(
            worktree: EngineFFI.toFFI(worktree),
            abbreviatedFolder: abbreviatedFolder
        )
        .map(EngineFFI.fromFFI)
    }

    /// 筛选需在后台查找挂载的外部工作树路径。
    public func worktreePathsToLocate(_ worktrees: [Worktree]) -> [String] {
        ffi.worktreePathsToLocate(worktrees: worktrees.map(EngineFFI.toFFI))
    }

    /// 将服务器上的远端路径解析为当前已知的本机路径。
    public func resolveLocalPath(forRemotePath remotePath: String) -> String? {
        ffi.resolveLocalPathForRemote(remotePath: remotePath)
    }

    /// 载入打开仓库时读出的本机位置配置。
    public func load(
        _ location: ServerLocalLocation,
        for repository: RepositoryLocation,
        mountsInBackground: Bool
    ) -> HeadlessFolderProbeCommand? {
        ffi.load(
            location: location.ffiValue,
            repository: EngineFFI.toFFI(repository),
            mountsInBackground: mountsInBackground
        )
        .map(EngineFFI.fromFFI)
    }

    /// 切换运行期本机位置配置。
    public func apply(_ location: ServerLocalLocation) -> HeadlessFolderProbeCommand? {
        ffi.apply(location: location.ffiValue).map(EngineFFI.fromFFI)
    }

    /// 持久化并应用新的本机位置配置。
    public func save(
        _ location: ServerLocalLocation,
        persistence: any PersistencePort
    ) -> HeadlessFolderProbeCommand? {
        let command =
            if let fileStore = persistence as? FilePersistenceStore {
                ffi.saveWithFilePersistence(
                    location: location.ffiValue,
                    persistence: fileStore.ffi
                )
            } else {
                ffi.save(
                    location: location.ffiValue,
                    persistence: PersistencePortBridge(persistence: persistence)
                )
            }

        return command.map(EngineFFI.fromFFI)
    }

    /// 回填异步文件夹探测结果。
    @discardableResult
    public func completeFolderProbe(token: UInt64, available: Bool) -> Bool {
        ffi.completeFolderProbe(token: token, available: available)
    }

    /// 回填同步文件夹核对结果。
    @discardableResult
    public func completeSyncFolderCheck(
        expectedLocation: ServerLocalLocation,
        available: Bool
    ) -> Bool {
        ffi.completeSyncFolderCheck(
            expectedLocation: expectedLocation.ffiValue,
            available: available
        )
    }

    /// 规划需要查找挂载的远端路径。
    public func planLocate(paths: [String], refreshes: Bool) -> [HeadlessLocateTaskPlan] {
        ffi.planLocate(paths: paths, refreshes: refreshes).map(EngineFFI.fromFFI)
    }

    /// 回填单条目录查找结果。
    @discardableResult
    public func completeLocate(path: String, token: UInt64, foundLocalPath: String?) -> Bool {
        ffi.completeLocate(path: path, token: token, foundLocalPath: foundLocalPath)
    }

    /// 直接记录已知并核对通过的远端目录挂载映射。
    public func recordFound(remotePath: String, localPath: String) {
        ffi.recordFound(remotePath: remotePath, localPath: localPath)
    }

    /// 重连后规划对所有此前记为 `NotMounted` 目录的重新查找任务。
    public func planRelocateUnmounted() -> [HeadlessLocateTaskPlan] {
        ffi.planRelocateUnmounted().map(EngineFFI.fromFFI)
    }

    /// 本机卷列表变化后重新探测文件夹并规划重查所有已查过目录。
    public func planVolumesChanged() -> HeadlessVolumesChangedPlan {
        EngineFFI.fromFFI(ffi.planVolumesChanged())
    }

    /// 清除待执行的后台静默挂载标记。
    public func clearBackgroundMountPending() {
        ffi.clearBackgroundMountPending()
    }

    /// 原子消费一次开仓周期的后台静默重挂资格。
    public func takeBackgroundMountPlan() -> HeadlessBackgroundMountPlan? {
        ffi.takeBackgroundMountPlan().map(EngineFFI.fromFFI)
    }

    /// 评估当前是否满足后台静默自动重挂条件。
    public func evaluateBackgroundMountEligibility(
        supportedMethods: [RemoteMountMethod],
        sshfsFolderIsVolumeRoot: Bool
    ) -> Bool {
        ffi.evaluateBackgroundMountEligibility(
            supportedMethods: supportedMethods.map(\.ffiValue),
            sshfsFolderIsVolumeRoot: sshfsFolderIsVolumeRoot
        )
    }

    /// 开始一次挂载操作并分配令牌。
    public func beginMount() -> HeadlessMountTicket? {
        ffi.beginMount().map(EngineFFI.fromFFI)
    }

    /// 结束并结算挂载结果。
    public func finishMount(
        ticket: HeadlessMountTicket,
        result: HeadlessMountResult,
        persistence: any PersistencePort
    ) -> HeadlessMountFinishOutcome {
        let outcome =
            if let fileStore = persistence as? FilePersistenceStore {
                ffi.finishMountWithFilePersistence(
                    ticket: EngineFFI.toFFI(ticket),
                    result: EngineFFI.toFFI(result),
                    persistence: fileStore.ffi
                )
            } else {
                ffi.finishMount(
                    ticket: EngineFFI.toFFI(ticket),
                    result: EngineFFI.toFFI(result),
                    persistence: PersistencePortBridge(persistence: persistence)
                )
            }

        return EngineFFI.fromFFI(outcome)
    }

    /// 关仓或重置时清空全部查找、挂载与监听状态。
    public func reset() {
        ffi.reset()
    }
}

// MARK: - HeadlessShowInFinderFlow

/// Show in Finder 4 步无头流程状态机：薄桥接至 Rust ``FfiShowInFinderFlowEngine``。
@MainActor
public final class HeadlessShowInFinderFlow {
    /// 底层 Rust 流程状态机。
    package let ffi: FfiShowInFinderFlowEngine

    /// 关联主机别名。
    public var host: String {
        ffi.host()
    }

    /// 待显示的远端路径列表。
    public var paths: [String] {
        ffi.paths()
    }

    /// 当前流程步骤。
    public var step: HeadlessShowInFinderStep {
        EngineFFI.fromFFI(ffi.step())
    }

    /// 流程是否仍处于连接、查找或挂载的进行中阶段。
    public var isInProgress: Bool {
        ffi.isInProgress()
    }

    /// 用户是否已取消。
    public var isCancelled: Bool {
        ffi.isCancelled()
    }

    /// 弹窗是否已标记关闭。
    public var isClosed: Bool {
        ffi.isClosed()
    }

    /// 创建 Show in Finder 流程状态机。
    public init(
        mounts: HeadlessMountStateEngine,
        host: String,
        paths: [String],
        isConnected: Bool
    ) {
        ffi = FfiShowInFinderFlowEngine(
            mounts: mounts.ffi,
            host: host,
            paths: paths,
            isConnected: isConnected
        )
    }

    /// 标记用户取消。
    public func cancel() {
        ffi.cancel()
    }

    /// 幂等标记弹窗已关闭。
    @discardableResult
    public func markClosed() -> Bool {
        ffi.markClosed()
    }

    /// 连接成功推进。
    public func onConnected() -> HeadlessShowInFinderTransition {
        EngineFFI.fromFFI(ffi.onConnected())
    }

    /// 连接失败推进。
    public func onConnectionFailed() -> HeadlessShowInFinderTransition {
        EngineFFI.fromFFI(ffi.onConnectionFailed())
    }

    /// 连接提前结束推进。
    public func onConnectionEnded() -> HeadlessShowInFinderTransition {
        EngineFFI.fromFFI(ffi.onConnectionEnded())
    }

    /// 查找结束推进。
    public func onSearchFinished(abbreviatedFolder: String?) -> HeadlessShowInFinderTransition {
        EngineFFI.fromFFI(ffi.onSearchFinished(abbreviatedFolder: abbreviatedFolder))
    }

    /// 交互挂载结束推进。
    public func onMountFinished() -> HeadlessShowInFinderTransition {
        EngineFFI.fromFFI(ffi.onMountFinished())
    }

    /// 表单保存并等待自动查找完成后解析最终本机路径列表。
    public func resolveSavedPaths() -> [URL]? {
        ffi.resolveSavedPaths()?.map { URL(filePath: $0) }
    }
}
