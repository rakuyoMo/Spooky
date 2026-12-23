import Foundation

// MARK: - FileWatcherToken

/// 一次本机目录监听的取消令牌，停止后不再向调用方交付变更事件。
package protocol FileWatcherToken: Sendable {
    /// 停止监听并释放底层系统资源。
    @MainActor
    func stop()
}

// MARK: - FileWatcherPort

/// 本机工作区递归文件变更监听端口，由跨平台服务层桥接 Rust 文件监听实现，测试可注入替身。
package protocol FileWatcherPort: Sendable {
    /// 开始递归监听指定路径，短时间内的连续写入由实现层防抖后经 `onChange` 通知。
    ///
    /// - Parameters:
    ///   - path: 本机仓库根目录路径。
    ///   - onChange: 检测到目录变更时的主线程回调。
    /// - Returns: 用于停止此次监听的令牌。
    @MainActor
    func watch(path: String, onChange: @escaping @MainActor @Sendable () -> Void) -> any FileWatcherToken
}

// MARK: - NoopFileWatcher

/// 不监听任何事件的空实现，供无头核心引擎与单元测试使用。
package struct NoopFileWatcher: FileWatcherPort {
    /// 空令牌，停止时不执行任何操作。
    private struct Token: FileWatcherToken {
        /// 无底层资源需要释放。
        @MainActor
        func stop() { }
    }

    /// 创建空监听器。
    package init() { }

    /// 返回空令牌，不注册系统事件流。
    @MainActor
    package func watch(path _: String, onChange _: @escaping @MainActor @Sendable () -> Void) -> any FileWatcherToken {
        Token()
    }
}
