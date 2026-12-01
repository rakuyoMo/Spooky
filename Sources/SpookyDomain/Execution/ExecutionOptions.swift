// MARK: - OutputMode

/// 每条命令独立选择标准输出的去向，标准错误始终保留作诊断。
public enum OutputMode: Sendable {
    /// 在大小上限内保留完整结果。
    case buffered

    /// 连续向订阅者发送数据块，结果中不再保留标准输出。
    case streamed
}

// MARK: - ExecutionOptions

/// 每条命令的退出码、输出去向与回调交互方式，随请求传入本机或服务器。
package struct ExecutionOptions: Sendable {
    /// 视为成功的退出码。
    package var acceptedExitCodes: Set<Int32>

    /// 标准输出的去向。
    package var outputMode: OutputMode

    /// 操作是否可以发出需要用户回答的回调。
    package var allowsInteraction: Bool

    /// 日常命令收集标准输出并要求成功退出，非交互任务可显式关闭回调。
    package init(acceptedExitCodes: Set<Int32> = [0], outputMode: OutputMode = .buffered, allowsInteraction: Bool = true) {
        self.acceptedExitCodes = acceptedExitCodes
        self.outputMode = outputMode
        self.allowsInteraction = allowsInteraction
    }
}
