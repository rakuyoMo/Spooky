import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Undo

extension RepositoryTags {
    /// 发布标签之前读出撤销时的租约：本地标签指向的对象，附注标签是标签对象本身；只读本机，不连接远端。
    ///
    /// 推送是否新建了远端标签由这次推送的逐条结果判断，见 ``PushLog``。
    ///
    /// - Parameter name: 标签短名。
    public func publicationLease(of name: String) async throws -> String {
        try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoTagPublicationLease(
                runner: ffiRunner,
                name: name,
                cancelToken: token
            )
        }
    }

    /// 撤销发布标签：在远端删掉它，远端标签必须仍指向发布时的对象，被别人改过时推送被拒绝，原样报错。
    ///
    /// 前提是这个远端还在；不在时抛出 ``RepositoryUndoError/repositoryChanged``，不连接远端。
    ///
    /// - Parameters:
    ///   - name: 标签短名。
    ///   - remote: 发布到的远端名。
    ///   - object: 由 ``publicationLease(of:)`` 读出的对象。
    public func undoPublish(
        _ name: String,
        on remote: String,
        object: String,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        // Rust 仍按命令执行次序流出进度，由调用方同步转发到活动记录。
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoUndoPublishTag(
                runner: ffiRunner,
                name: name,
                remote: remote,
                object: object,
                sink: sink,
                cancelToken: token
            )
        }
    }
}
