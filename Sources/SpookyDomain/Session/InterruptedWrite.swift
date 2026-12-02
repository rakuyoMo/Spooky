import Foundation

// MARK: - InterruptedWrite

/// 因断线而结果未知的写操作；重连核对后据此告诉用户 HEAD 是否变化。
public struct InterruptedWrite: Sendable, Equatable {
    /// 结构化操作描述符。
    public let operation: OperationDescriptor

    /// 写入前状态快照中的分支与 HEAD。
    public let branch: BranchStatus?

    /// 中断发生的时间，只采用在此之后完成的核对结果。
    public let time: Date

    /// 写入前快照中的远端跟踪分支与提交，核对获取、推送是否已改动它们。
    public var remoteReferences: [String: String]

    /// 创建中断写操作记录。
    public init(
        operation: OperationDescriptor,
        branch: BranchStatus?,
        time: Date,
        remoteReferences: [String: String] = [:]
    ) {
        self.operation = operation
        self.branch = branch
        self.time = time
        self.remoteReferences = remoteReferences
    }
}
