import Foundation

/// 领域层提交 Git 参数、标准输入和执行选项，进程或 SSH 由宿主实现。
package protocol GitTransportPort: Sendable {
    /// 等待完整结果；取消当前任务结束远端或本机尚在执行的操作。
    func execute(
        _ arguments: [String],
        input: Data?,
        options: ExecutionOptions,
        onOutput: (@Sendable (GitOutputEvent) -> Void)?
    ) async throws -> GitCommandResult
}
