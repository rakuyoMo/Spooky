import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RustFileWatcher

/// 跨平台本机工作区递归文件监听端口实现，由 Rust 核心的 `FfiFileWatcher` 驱动防抖与停止门禁。
package struct RustFileWatcher: FileWatcherPort {
    /// 创建 Rust 文件监听适配器。
    package init() { }

    /// 启动指定工作区目录的递归监听，返回双层停止门禁令牌。
    ///
    /// - Parameters:
    ///   - path: 本机仓库根目录路径。
    ///   - onChange: 防抖窗口结束后在主线程执行的刷新回调。
    /// - Returns: 用于同步停止底层监听并释放回调闭包的令牌。
    @MainActor
    package func watch(
        path: String,
        onChange: @escaping @MainActor @Sendable () -> Void
    ) -> any FileWatcherToken {
        RustFileWatcherToken(path: path, onChange: onChange)
    }
}

// MARK: - RustFileWatcherToken

/// 持有 Rust 监听句柄与主线程回调门禁的生命周期令牌；停止或销毁时同步截断后续回调。
@MainActor
private final class RustFileWatcherToken: FileWatcherToken {
    /// 主线程回调门禁，在 `stop()` 时同步丢弃尚未执行的投递任务。
    private let gate: WatcherCallbackGate

    /// 跨平台 Rust 文件监听器句柄，允许在 `deinit` 中直接发起同步停止。
    private nonisolated let watcher: FfiFileWatcher

    /// 启动底层 Rust 文件监听器并绑定跨线程回调桥接。
    ///
    /// - Parameters:
    ///   - path: 被监听的工作区根目录路径。
    ///   - onChange: 主线程上的文件变更处理闭包。
    init(
        path: String,
        onChange: @escaping @MainActor @Sendable () -> Void
    ) {
        let gate = WatcherCallbackGate(onChange: onChange)
        self.gate = gate

        let bridge = WatcherSinkBridge(gate: gate)
        watcher = FfiFileWatcher.start(path: path, sink: bridge)
    }

    /// 对象释放时兜底停止底层 Rust 监听器，确保不残留后台监听与回调。
    deinit {
        watcher.stop()
    }

    /// 先关闭主线程门禁并释放回调闭包，再同步停止底层 Rust 监听器。
    @MainActor
    func stop() {
        gate.close()
        watcher.stop()
    }
}

// MARK: - WatcherCallbackGate

/// 主线程回调门禁：在停止时同步置位并清空闭包，阻断已派发到主队列但尚未执行的历史回调。
@MainActor
private final class WatcherCallbackGate {
    /// 标记监听令牌是否已停止，停止后忽略所有待执行的回调投递。
    private var isStopped = false

    /// 宿主传入的变更回调；停止时置空以解除潜在的捕获引用。
    private var onChange: (@MainActor @Sendable () -> Void)? = nil

    /// 初始化主线程回调门禁。
    ///
    /// - Parameter onChange: 待投递的主线程变更回调。
    init(onChange: @escaping @MainActor @Sendable () -> Void) {
        self.onChange = onChange
    }

    /// 若门禁尚未关闭，则在主线程执行宿主变更回调。
    func deliver() {
        guard !isStopped, let onChange else {
            return
        }

        onChange()
    }

    /// 同步关闭门禁并释放回调闭包，防止停止后触发刷新。
    func close() {
        isStopped = true
        onChange = nil
    }
}

// MARK: - WatcherSinkBridge

/// 遵循 `FfiFileWatcherSink` 的线程安全桥接器，将 Rust 后台线程通知转发至主线程门禁。
private final class WatcherSinkBridge: FfiFileWatcherSink, Sendable {
    /// 主线程回调门禁；停止时 Rust 侧置空 `sink` 立即释放本桥接器，不构成引用环。
    private let gate: WatcherCallbackGate

    /// 初始化桥接器并关联主线程门禁。
    ///
    /// - Parameter gate: 负责主线程交付与停止截断的门禁对象。
    init(gate: WatcherCallbackGate) {
        self.gate = gate
    }

    /// 接收 Rust 防抖协程通知，并异步派发至主线程门禁交付。
    func onChange() {
        Task { @MainActor [gate] in
            gate.deliver()
        }
    }
}
