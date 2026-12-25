import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessAutoFetchCheckPlan

/// 一次自动获取周期检查的调度裁决结果。
public enum HeadlessAutoFetchCheckPlan: Sendable, Equatable {
    /// 不满足前提条件，本次跳过。
    case skip

    /// 进入仓库触发但快照或连接尚未就绪，保留待执行状态等待下一拍。
    case deferredUntilReady

    /// 已筛出到期远端候选名单，交由外层过滤并逐一入队获取。
    case candidates(
        repository: RepositoryLocation,
        dueRemotes: [String],
        requiresHost: Bool,
        entering: Bool
    )
}

// MARK: - HeadlessAutoFetchEngine

/// 跨平台无头自动获取调度状态机：薄桥接至 Rust ``FfiAutoFetchEngine``。
@MainActor
public final class HeadlessAutoFetchEngine {
    /// 开始或重新开始计时后，第一次检查前的等待（秒）。
    public static let initialDelay: TimeInterval = 10

    /// 之后两次检查的间隔（秒）；远端是否到期另按设置的间隔判断。
    public static let checkInterval: TimeInterval = 160

    /// 底层 Rust 自动获取调度状态机。
    package let ffi: FfiAutoFetchEngine

    /// 读取当前持久化配置中的自动获取间隔（秒）。
    public var interval: Int {
        Int(ffi.interval())
    }

    /// 读取当前持久化配置中的 “进入仓库视图时获取” 开关。
    public var fetchesOnEnter: Bool {
        ffi.fetchesOnEnter()
    }

    /// 返回下一次计划检查的时刻；暂停或间隔为 Never 且没有待执行进入获取时为 `nil`。
    public var nextCheck: Date? {
        ffi.nextCheck().map(Date.init(timeIntervalSince1970:))
    }

    /// 返回当前是否仍有待执行的进入获取请求。
    public var isPendingEnterFetch: Bool {
        ffi.isPendingEnterFetch()
    }

    /// 返回调度器是否已启动。
    public var isStarted: Bool {
        ffi.isStarted()
    }

    /// 返回当前是否正在进行检查。
    public var isChecking: Bool {
        ffi.isChecking()
    }

    /// 构造无头自动获取调度状态机。
    ///
    /// - Parameters:
    ///   - handle: 关联的无头仓库句柄。
    ///   - settings: 引擎运行配置存储。
    ///   - clock: 可控时钟函数；省略时默认读取系统时间。
    public init(
        handle: RepositoryEngineHandle,
        settings: EngineSettingsStore,
        clock: (@Sendable () -> Date)? = nil
    ) {
        ffi = FfiAutoFetchEngine(
            handle: handle.ffi,
            settings: settings.ffi,
            clock: clock.map(EngineClockBridge.init)
        )
    }

    /// 标记或清除检查进行中状态。
    public func setChecking(_ checking: Bool) {
        ffi.setChecking(checking: checking)
    }

    /// 启动调度并订阅配置变更。
    public func start() {
        ffi.start()
    }

    /// 停止调度并退订配置变更。
    public func stop() {
        ffi.stop()
    }

    /// 进入仓库视图时安排进入获取或回退为周期重新计时。
    public func entered() {
        ffi.entered()
    }

    /// 从当前时刻起重新计时（10 秒后检查，间隔为 `0` 时停止）。
    public func restart() {
        ffi.restart()
    }

    /// 暂停周期检查与待执行进入获取。
    public func pause() {
        ffi.pause()
    }

    /// 显式推送运行配置快照变化给调度状态机。
    public func onSettingsChanged(_ snapshot: EngineSettings) {
        ffi.onSettingsChanged(snapshot: snapshot.ffiValue)
    }

    /// 判定在 `now` 时刻是否到期且未处于检查重入中。
    public func isDue(at now: Date) -> Bool {
        ffi.isDue(nowUnixSecs: now.timeIntervalSince1970)
    }

    /// 在指定时刻评估本次自动获取检查条件并筛出到期远端。
    public func prepareCheck(
        at now: Date,
        showsRepository: Bool,
        isNetworkAvailable: Bool
    ) -> HeadlessAutoFetchCheckPlan {
        let plan = ffi.prepareCheck(
            nowUnixSecs: now.timeIntervalSince1970,
            showsRepository: showsRepository,
            isNetworkAvailable: isNetworkAvailable
        )

        return Self.convertPlan(plan)
    }

    /// 异步过滤 `skipFetchAll` 及本机仓库中无主机地址的远端。
    package func filterTargets(
        runner: FfiGitRunner,
        dueRemotes: [String],
        requiresHost: Bool,
        cancelToken: FfiCancelToken? = nil
    ) async -> [String] {
        await ffi.filterTargets(
            runner: runner,
            dueRemotes: dueRemotes,
            requiresHost: requiresHost,
            cancelToken: cancelToken
        )
    }

    /// 逐远端入队前复核是否允许继续获取下一个远端。
    public func canContinueStep(
        expectedRepository: RepositoryLocation,
        entering: Bool,
        showsRepository: Bool
    ) -> Bool {
        ffi.canContinueStep(
            expectedRepository: EngineFFI.toFFI(expectedRepository),
            entering: entering,
            showsRepository: showsRepository
        )
    }
}

// MARK: - Private Conversions

extension HeadlessAutoFetchEngine {
    /// 将 ``FfiAutoFetchCheckPlan`` 转为领域裁决模型。
    private static func convertPlan(_ plan: FfiAutoFetchCheckPlan) -> HeadlessAutoFetchCheckPlan {
        switch plan {
        case .skip:
            .skip

        case .deferredUntilReady:
            .deferredUntilReady

        case .candidates(let repository, let dueRemotes, let requiresHost, let entering):
            .candidates(
                repository: EngineFFI.fromFFI(repository),
                dueRemotes: dueRemotes,
                requiresHost: requiresHost,
                entering: entering
            )
        }
    }
}
