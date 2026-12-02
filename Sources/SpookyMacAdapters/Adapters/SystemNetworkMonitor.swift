import Foundation
import Network
import SpookyDomain

// MARK: - SystemNetworkPath

/// 基于 macOS `NWPathMonitor` 的网络路径探测器，供本机仓库的自动获取判断主机是否可达。
@MainActor
public final class SystemNetworkPath: NetworkMonitorPort {
    /// App 共用的一份网络路径监视器。
    public static let shared = SystemNetworkPath()

    /// 系统网络路径的监视器。
    private let monitor = NWPathMonitor()

    /// 是否已开始监视。
    private var isStarted = false

    /// 系统网络路径是否可用。
    public var isSatisfied: Bool { monitor.currentPath.status == .satisfied }

    /// 创建独立的系统网络路径监视器。
    public init() { }

    /// 开始监视；路径要在开始后才读得准，第一次检查前的等待足够它读到。
    public func start() {
        guard !isStarted else {
            return
        }

        isStarted = true
        monitor.start(queue: DispatchQueue(label: "com.rakuyo.spooky.network-path"))
    }
}
