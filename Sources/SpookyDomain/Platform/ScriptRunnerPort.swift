// MARK: - ScriptCallbackCommand

/// 自定义工具栏脚本运行期间通过 `spooky` 命令发回的宿主回调指令。
package enum ScriptCallbackCommand: Sendable, Equatable {
    /// 请求宿主发送系统通知。
    case notify(title: String, body: String)

    /// 请求宿主在发起窗口弹出提示对话框。
    case dialog(title: String, message: String)
}

// MARK: - ScriptExecutionRequest

/// 一次自定义工具栏脚本执行的纯值请求，不包含进程或管道句柄。
package struct ScriptExecutionRequest: Sendable, Equatable {
    /// 要执行的脚本文本。
    package let script: String

    /// 脚本对应的目标仓库位置。
    package let repository: RepositoryLocation

    /// 附加进脚本进程的环境变量键值表。
    package let environment: [String: String]

    /// 创建自定义脚本执行请求。
    ///
    /// - Parameters:
    ///   - script: 脚本正文。
    ///   - repository: 当前仓库位置。
    ///   - environment: 传递给脚本的 `SPOOKY_*` 及自定义环境变量。
    package init(script: String, repository: RepositoryLocation, environment: [String: String]) {
        self.script = script
        self.repository = repository
        self.environment = environment
    }
}

// MARK: - ScriptExecutionResult

/// 自定义工具栏脚本结束后的纯值结果。
package struct ScriptExecutionResult: Sendable, Equatable {
    /// 进程退出码；0 表示成功。
    package let exitCode: Int32

    /// 合并后的标准输出与标准错误尾部摘要。
    package let output: String

    /// 创建脚本执行结果。
    ///
    /// - Parameters:
    ///   - exitCode: 进程退出码。
    ///   - output: 输出摘要。
    package init(exitCode: Int32, output: String) {
        self.exitCode = exitCode
        self.output = output
    }
}

// MARK: - ScriptRunnerPort

/// 自定义工具栏脚本运行端口，由宿主平台执行脚本并回传回调指令。
package protocol ScriptRunnerPort: Sendable {
    /// 执行自定义脚本并在运行期间交付回调指令。
    ///
    /// - Parameters:
    ///   - request: 脚本内容、仓库与环境变量。
    ///   - onCommand: 脚本发回的宿主指令回调。
    /// - Returns: 脚本退出码与输出摘要。
    func run(
        _ request: ScriptExecutionRequest,
        onCommand: @escaping @MainActor @Sendable (ScriptCallbackCommand) -> Void
    ) async throws -> ScriptExecutionResult
}
