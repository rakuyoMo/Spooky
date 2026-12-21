import Foundation
import SpookyCoreBindings

// MARK: - PullRequestCheckLog

/// 一个作业的日志：去掉时间戳、终端控制码与分组标记后的各行。
public struct PullRequestCheckLog: Sendable, Hashable {
    /// 日志的各行。
    public let lines: [String]

    /// 从作业日志的原文取出各行，经 Rust 核心清理时间戳、终端控制码与分组标记。
    ///
    /// - Parameters:
    ///   - text: 日志的原文。
    ///   - service: 日志所在的服务。
    public init(text: String, service: HostingService) {
        lines = hostingCleanCheckLog(
            text: text,
            service: service == .github ? .gitHub : .gitLab
        )
    }

    /// 创建日志；测试使用。
    public init(lines: [String]) {
        self.lines = lines
    }
}
