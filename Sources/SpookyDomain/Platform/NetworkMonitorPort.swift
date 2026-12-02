// MARK: - NetworkMonitorPort

/// 系统网络路径可用性探测端口，供本机仓库自动获取判断远端主机是否可达。
package protocol NetworkMonitorPort: Sendable {
    /// 当前网络路径是否可用。
    @MainActor
    var isSatisfied: Bool { get }

    /// 启动底层网络路径监测，重复调用保持幂等。
    @MainActor
    func start()
}

// MARK: - StaticNetworkMonitor

/// 返回固定网络状态的探测端口，供无头核心引擎与单元测试注入。
package struct StaticNetworkMonitor: NetworkMonitorPort {
    /// 固定的网络可用性结果。
    package let isSatisfied: Bool

    /// 按固定状态创建测试探测端口。
    ///
    /// - Parameter isSatisfied: 网络路径是否可用，默认可用。
    package init(isSatisfied: Bool = true) {
        self.isSatisfied = isSatisfied
    }

    /// 静态端口无需启动后台监测。
    @MainActor
    package func start() { }
}
