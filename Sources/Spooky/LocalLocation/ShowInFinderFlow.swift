import Foundation
import Observation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - ShowInFinderFlow

/// 服务器仓库不能直接在 Finder 中显示时的流程：连上 B、重新查找，方式是挂载时由 Spooky 挂载，都不行时换成本机位置表单；
/// 拿到本机位置后在 Finder 中选中目标。
///
/// 只经仓库的本机位置状态与给定的连接动作工作，不依赖仓库窗口的会话。
@MainActor
@Observable
final class ShowInFinderFlow {
    /// 流程现在的一步。
    enum Step {
        /// 正在连接 B。
        case connecting

        /// 正在查找。
        case searching

        /// Spooky 正在挂载。
        case mounting

        /// 没连上 B。
        case failed(CoreFailure)

        /// 换成了本机位置表单。
        case form(LocalLocationForm)
    }

    /// 连接 B 的结果。
    enum ConnectionResult {
        /// 连上了，带仓库的执行器。
        case connected(GitRunner)

        /// 没连上。
        case failed(CoreFailure)

        /// 流程不能再继续，如仓库已关闭。
        case ended
    }

    /// 跨平台无头流程状态机。
    @ObservationIgnored
    let core: HeadlessShowInFinderFlow

    /// 仓库的本机位置状态。
    let mounts: RepositoryMountState

    /// 主机别名。
    let host: String

    /// B 上要在 Finder 中选中的路径。
    let paths: [String]

    /// 现在的一步。
    private(set) var step: Step

    /// 流程结束后的收尾：sheet 已关闭，已开始的连接、查找、挂载与表单的核对都已结束；仓库管理与最近克隆用它交还连接。
    @ObservationIgnored
    var onFinish: (() -> Void)? = nil

    /// 连上 B 并取得仓库的执行器。
    @ObservationIgnored
    private let connect: () async -> ConnectionResult

    /// sheet 出现时开始的那一次流程。
    @ObservationIgnored
    private var running: Task<Void, Never>? = nil

    /// 表单设置成功后，等本机位置再打开 Finder 的任务。
    @ObservationIgnored
    private var revealing: Task<Void, Never>? = nil

    /// 流程是否仍处于连接、查找或挂载的进行中阶段；失败或切换到表单后为假。
    var isInProgress: Bool {
        _ = step
        return core.isInProgress
    }

    /// 创建流程。
    ///
    /// - Parameters:
    ///   - mounts: 仓库的本机位置状态。
    ///   - host: 主机别名。
    ///   - paths: B 上要在 Finder 中选中的路径。
    ///   - isConnected: 现在是否连着 B；没连着时从 “正在连接” 开始。
    ///   - connect: 连上 B 并取得仓库的执行器。
    init(
        mounts: RepositoryMountState,
        host: String,
        paths: [String],
        isConnected: Bool,
        connect: @escaping () async -> ConnectionResult
    ) {
        core = HeadlessShowInFinderFlow(
            mounts: mounts.core,
            host: host,
            paths: paths,
            isConnected: isConnected
        )
        self.mounts = mounts
        self.host = host
        self.paths = paths
        self.connect = connect
        step = isConnected ? .searching : .connecting
    }

    /// sheet 出现时开始流程，只开始一次。
    ///
    /// 流程在独立的任务里执行，sheet 关闭不会打断已经开始的连接、查找与挂载。
    ///
    /// - Parameters:
    ///   - reveal: 拿到本机位置时关闭 sheet，并在 Finder 中选中这些本机路径。
    ///   - end: 流程不能再继续时关闭 sheet，如仓库在这期间关闭。
    func start(reveal: @escaping ([URL]) -> Void, end: @escaping () -> Void) {
        guard running == nil else {
            return
        }

        running = Task {
            if let urls = await run() {
                reveal(urls)
            } else if !core.isCancelled, isInProgress {
                // 没有换成错误区或表单就结束了：仓库在这期间关闭
                end()
            }
        }
    }

    /// 依次连接、查找与挂载，都不行时换成本机位置表单。
    ///
    /// - Returns: 拿到本机位置时是要在 Finder 中选中的本机路径；没连上、换成表单、已经取消或仓库已关闭时为 nil。
    func run() async -> [URL]? {
        let runner: GitRunner

        switch await connect() {
        case .connected(let connected):
            runner = connected

            guard core.onConnected() != .stop else {
                return nil
            }

        case .failed(let failure):
            _ = core.onConnectionFailed()
            show(.failed(failure))
            return nil

        case .ended:
            _ = core.onConnectionEnded()
            return nil
        }

        step = .searching
        await mounts.relocateRepository(host: host, runner: runner)

        let abbreviatedFolder = mounts.location.folder.map { HomePath.abbreviated($0.path) }

        switch core.onSearchFinished(abbreviatedFolder: abbreviatedFolder) {
        case .reveal(let localPaths):
            return localPaths.map { URL(filePath: $0) }

        case .mount:
            step = .mounting
            await mounts.mountRepository(host: host, runner: runner, interactive: true)
            return handleMountFinished(runner: runner)

        case .showForm(let reason, let failure):
            showForm(
                runner: runner,
                reason: reason.map(PromptLocalizer.revealFinderIssue),
                failure: failure.map {
                    LocalLocationFailure(reasonKind: $0.reasonKind, output: $0.output).message
                }
            )
            return nil

        case .search, .failed, .ended, .stop:
            return nil
        }
    }

    /// 本机位置表单设置成功后的目标：改成自动查找时等保存后开始的那次查找结束。
    ///
    /// - Returns: 拿到本机位置时是要在 Finder 中选中的本机路径；仍然拿不到时为 nil。
    func savedLocation() async -> [URL]? {
        if let path = mounts.repository?.path {
            await mounts.waitForSearch(of: path)
        }

        return core.resolveSavedPaths()
    }

    /// 本机位置表单关闭：设置成功时等拿到本机位置后交给 `reveal`。
    ///
    /// - Parameters:
    ///   - saved: 表单是否记下了本机位置。
    ///   - reveal: 在 Finder 中选中这些本机路径。
    func formClosed(saved: Bool, reveal: @escaping ([URL]) -> Void) {
        guard saved else {
            return
        }

        revealing = Task {
            if let urls = await savedLocation() {
                reveal(urls)
            }
        }
    }

    /// 取消：sheet 随即关闭，进行中的连接、查找与挂载照常结束，设置不变。
    func cancel() {
        core.cancel()
    }

    /// sheet 已关闭：等已开始的连接、查找、挂载、表单的核对与设置后的查找都结束，再执行一次收尾。
    func closed() {
        guard core.markClosed() else {
            return
        }

        Task {
            await running?.value

            if case .form(let form) = step {
                await form.waitForCheck()
            }

            await revealing?.value
            onFinish?()
        }
    }
}

// MARK: - Private

extension ShowInFinderFlow {
    /// 处理交互式挂载结束后的状态流转。
    private func handleMountFinished(runner: GitRunner) -> [URL]? {
        switch core.onMountFinished() {
        case .reveal(let localPaths):
            return localPaths.map { URL(filePath: $0) }

        case .showForm(let reason, let failure):
            showForm(
                runner: runner,
                reason: reason.map(PromptLocalizer.revealFinderIssue),
                failure: failure.map {
                    LocalLocationFailure(reasonKind: $0.reasonKind, output: $0.output).message
                }
            )
            return nil

        case .search, .mount, .failed, .ended, .stop:
            return nil
        }
    }

    /// 在对话框的动画里换一步：内容换成错误区或表单时，sheet 的高度随之动画。
    private func show(_ step: Step) {
        DialogAnimation.perform {
            self.step = step
        }
    }

    /// 换成本机位置表单；已经取消、或仓库在这期间关闭时不换。
    private func showForm(runner: GitRunner, reason: String?, failure: String?) {
        guard !core.isCancelled, mounts.repository != nil else {
            return
        }

        let form = LocalLocationForm(
            mounts: mounts,
            host: host,
            runner: runner,
            reason: reason,
            failure: failure
        )

        show(.form(form))
    }
}
