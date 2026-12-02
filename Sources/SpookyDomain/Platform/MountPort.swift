// MARK: - VolumeObserverToken

/// 一次系统卷挂载变更观察的取消令牌。
package protocol VolumeObserverToken: Sendable {
    /// 取消观察并移除底层系统通知订阅。
    @MainActor
    func stop()
}

// MARK: - VolumeObserverPort

/// 系统网络卷挂载与卸载变更观察端口，由宿主平台实现（macOS 为 `NSWorkspace` 卷通知）。
package protocol VolumeObserverPort: Sendable {
    /// 开始观察系统卷挂载与卸载事件。
    ///
    /// - Parameter onChange: 发生卷挂载或卸载时的主线程回调。
    /// - Returns: 用于停止观察的令牌。
    @MainActor
    func observeVolumeChanges(
        _ onChange: @escaping @MainActor @Sendable () -> Void
    ) -> any VolumeObserverToken
}

// MARK: - NoopVolumeObserver

/// 不订阅系统卷通知的空实现，供无头核心引擎与单元测试使用。
package struct NoopVolumeObserver: VolumeObserverPort {
    /// 空观察令牌。
    private struct Token: VolumeObserverToken {
        /// 无底层订阅需要释放。
        @MainActor
        func stop() { }
    }

    /// 创建空卷观察端口。
    package init() { }

    /// 返回空令牌，不注册系统通知。
    @MainActor
    package func observeVolumeChanges(
        _: @escaping @MainActor @Sendable () -> Void
    ) -> any VolumeObserverToken {
        Token()
    }
}
