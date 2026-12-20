import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RepositorySVN

/// 本机工作区与 git-svn 的同步入口。Git 远端由原有同步服务处理。
public struct RepositorySVN: Sendable {
    /// 绑定仓库及当前 Git 设置的执行器。
    public let runner: GitRunner

    /// 创建一次 SVN 查询或同步使用的服务。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 从本地仓库配置读取 SVN 远端及其主线、分支、标签映射。
    public func remotes(includingTrackedReferences: Bool = false) async throws -> [SVNRemote] {
        let remotes = try await withSvnFFI { ffiRunner, token in
            try await svnRemotes(
                runner: ffiRunner,
                includingTrackedReferences: includingTrackedReferences,
                cancelToken: token
            )
        }

        return remotes.map(SVNRemote.init(ffi:))
    }

    /// 更新所选 SVN 远端的跟踪引用。工作区可以有本地改动。
    public func fetch(_ remote: String) async throws {
        try await withSvnFFI { ffiRunner, token in
            try await svnFetch(
                runner: ffiRunner,
                remote: remote,
                cancelToken: token
            )
        }
    }

    /// 更新当前分支。标准 Git 变基状态供现有工作区继续或中止。
    public func update(_ remote: String) async throws {
        try await withSvnFFI { ffiRunner, token in
            try await svnUpdate(
                runner: ffiRunner,
                remote: remote,
                cancelToken: token
            )
        }
    }

    /// 有待核对的发布时返回其远端名，供重开窗口后恢复入口。
    public func pendingRemote() async throws -> String? {
        try await withSvnFFI { ffiRunner, token in
            try await svnPendingRemote(runner: ffiRunner, cancelToken: token)
        }
    }

    /// 生成发布确认所用的实际目标及按顺序排列的待发布提交。
    public func planPublish(to remote: String) async throws -> SVNPublishPlan {
        let plan = try await withSvnFFI { ffiRunner, token in
            try await svnPlanPublish(
                runner: ffiRunner,
                remote: remote,
                cancelToken: token
            )
        }

        return SVNPublishPlan(ffi: plan)
    }

    /// 再次核对确认范围，在网络写入前保存计划，结束、失败或取消后都回读 SVN。
    public func publish(
        _ confirmed: SVNPublishPlan,
        onVerification: @escaping @Sendable (SVNPublishResult) -> Void
    ) async throws {
        let ffiPlan = confirmed.ffiValue
        let sink = SvnVerificationSinkAdapter(handler: onVerification)

        try await withSvnFFI { ffiRunner, token in
            try await svnPublish(
                runner: ffiRunner,
                confirmed: ffiPlan,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 重试回读上一次发布并核对本地剩余提交。未核实前保留发布记录。
    public func verifyPublish(on remote: String) async throws -> SVNPublishResult {
        let result = try await withSvnFFI { ffiRunner, token in
            try await svnVerifyPublish(
                runner: ffiRunner,
                remote: remote,
                cancelToken: token
            )
        }

        return SVNPublishResult(ffi: result)
    }
}

// MARK: - Private

extension RepositorySVN {
    /// 确认远端包装器就绪，经协作取消执行 SVN FFI 调用，并统一转换服务层错误。
    private func withSvnFFI<T: Sendable>(
        _ operation: @escaping @Sendable (FfiGitRunner, FfiCancelToken) async throws -> T
    ) async throws -> T {
        try await runner.remote?.requireBundledWrapper()
        let ffiRunner = runner.ffi

        do {
            return try await withRustCancellation { token in
                try await operation(ffiRunner, token)
            }
        } catch {
            throw RustErrorMapping.mapSvnFailure(error)
        }
    }
}

// MARK: - SvnVerificationSinkAdapter

/// 将 Rust ``FfiSvnVerificationSink`` 的发布核对回调转发给宿主闭包。
private final class SvnVerificationSinkAdapter: FfiSvnVerificationSink {
    /// 宿主侧接收发布回读核对结果的回调。
    private let handler: @Sendable (SVNPublishResult) -> Void

    /// 使用宿主核对结果回调构造适配器。
    init(handler: @escaping @Sendable (SVNPublishResult) -> Void) {
        self.handler = handler
    }

    /// 接收 Rust 侧发出的 SVN 发布核对结果并转换为服务模型。
    func onVerification(result: FfiSvnPublishResult) {
        handler(SVNPublishResult(ffi: result))
    }
}
