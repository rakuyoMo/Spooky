import Foundation
import SpookyDomain
import SpookyMacAdapters

// MARK: - CloneMountState

/// 克隆完成后首次挂载的测试注入与任务代次状态。
struct CloneMountState {
    /// 克隆完成后立即挂载时使用的挂载器；测试可注入假实现避免调用真实系统挂载。
    var mounter: RemoteMounter? = nil

    /// 克隆完成后立即挂载时构造卷查找器的方式；测试可注入基于临时目录的查找器。
    var makeLocator: (@Sendable (String) -> RemoteMountLocator)? = nil

    /// 克隆挂载任务的最新标识，避免旧任务取消清理时覆盖同位置后续任务。
    var taskIDs: [RepositoryLocation: UUID] = [:]
}

// MARK: - Clone Lifecycle

extension SpookyApplicationController {
    /// 克隆完成后的统一调度：刷新正在展示该位置的书签详情，并对选定挂载方式的远端仓库立即挂载。
    ///
    /// - Parameter activity: 已完成的克隆活动。
    func handleFinishedClone(_ activity: CloneActivity) {
        let destination = activity.clone.destination

        for window in windows {
            window.repositoryManager?.cloneDidFinish(at: destination)
        }

        guard let localLocation = activity.localLocation, destination.host != nil else {
            return
        }

        ServerLocalLocation.store(localLocation, for: destination, persistence: engine.persistence)

        // 全屏进度页正在展示这次克隆时，交由完成后的打开流程统一在会话里挂载，避免重复挂载
        if windows.contains(where: { $0.cloneProgressActivity === activity }) {
            return
        }

        if let existing = windows.first(where: { !$0.showsManager && $0.session.repository == destination }) {
            existing.session.mountAddedRepository(localLocation)
            return
        }

        mountClonedRepository(destination, localLocation: localLocation)
    }

    /// 打开克隆完成的仓库；若克隆时选定了远端挂载方式，打开后立即经会话执行首次挂载。
    ///
    /// - Parameters:
    ///   - activity: 已完成的克隆活动。
    ///   - source: 发起打开的窗口。
    /// - Returns: 打开仓库的任务；未发起时为 nil。
    @discardableResult
    func openClonedRepository(_ activity: CloneActivity, from source: RepositoryWindowController) -> Task<Void, Never>? {
        openRepository(
            at: activity.clone.destination,
            from: source,
            inNewWindow: false,
            mountedAs: activity.localLocation
        )
    }

    /// 对尚未在任何仓库窗口中打开的远端仓库执行首次交互式挂载。
    ///
    /// - Parameters:
    ///   - location: 远端仓库位置。
    ///   - localLocation: 克隆时选定的挂载方式。
    /// - Returns: 挂载任务；非远端仓库时为 nil。
    @discardableResult
    func mountClonedRepository(
        _ location: RepositoryLocation,
        localLocation: ServerLocalLocation
    ) -> Task<Void, Never>? {
        guard let host = location.host else {
            return nil
        }

        let mountID = UUID()
        cloneMountState.taskIDs[location] = mountID
        cloneMountTasks[location]?.cancel()
        finderFlows[location, default: 0] += 1

        let task = Task { [weak self] in
            guard let self else {
                return
            }

            defer { finishCloneMount(at: location, mountID: mountID) }
            await performCloneMount(at: location, host: host, localLocation: localLocation)
        }

        cloneMountTasks[location] = task
        return task
    }
}

// MARK: - Private

extension SpookyApplicationController {
    /// 清理克隆挂载任务代次与访达引用计数；不再有其它窗口或流程持有时交还连接。
    private func finishCloneMount(at location: RepositoryLocation, mountID: UUID) {
        if cloneMountState.taskIDs[location] == mountID {
            cloneMountState.taskIDs[location] = nil
            cloneMountTasks[location] = nil
        }

        let remaining = (finderFlows[location] ?? 1) - 1
        finderFlows[location] = remaining > 0 ? remaining : nil

        if
            finderFlows[location] == nil,
            !windows.contains(where: { $0.showsManager && $0.session.selectedRecentLocation == location })
        {
            releaseConnection(location)
        }
    }

    /// 建立远端连接后以交互模式执行一次挂载；连接或取消失败时静默交由后续打开流程重试。
    private func performCloneMount(
        at location: RepositoryLocation,
        host: String,
        localLocation: ServerLocalLocation
    ) async {
        do {
            try Task.checkCancellation()
            let runner = try await engine.hosts.openedRunner(for: location)
            try Task.checkCancellation()

            let presenter = engine.callbacks
            let mounts = RepositoryMountState(
                transport: engine.transport,
                persistence: engine.persistence,
                volumeObserver: engine.volumeObserver,
                callbackHandler: { await presenter.respond(to: $0) }
            )

            if let mounter = cloneMountState.mounter {
                mounts.mounter = mounter
            }

            if let makeLocator = cloneMountState.makeLocator {
                mounts.makeLocator = makeLocator
            }

            mounts.load(localLocation, for: location, mountsInBackground: false)
            await mounts.mountRepository(host: host, runner: runner, interactive: true)
        } catch {
            // 首次连接或取消失败时保持沉默，后续打开仓库或 Show in Finder 会再次尝试
        }
    }
}
