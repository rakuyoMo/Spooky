import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - BranchDeletion

/// 连同跟踪的远端分支一起删除本地分支之前记下的内容，撤销时据此重建。
public struct BranchDeletion: Sendable {
    /// 本地分支的完整引用名。
    public let branch: String

    /// 本地分支指向的提交。
    public let object: String

    /// 本地分支的配置段，含上游设置。
    public let settings: [BranchSetting]

    /// 跟踪的远端分支：远端名、远端上的完整引用名与本机记录的提交；分支跟踪本地分支或没有上游时为 nil。
    public let upstream: (remote: String, branch: String, object: String)?

    /// 转换为 Rust FFI 分支删除记录。
    package var ffiValue: FfiBranchDeletion {
        FfiBranchDeletion(
            branch: branch,
            object: object,
            settings: settings.map(\.ffiValue),
            upstream: upstream.map {
                FfiBranchDeletionUpstream(
                    remote: $0.remote,
                    branch: $0.branch,
                    object: $0.object
                )
            }
        )
    }

    /// 从 Rust FFI 分支删除记录构造服务模型。
    package init(ffi deletion: FfiBranchDeletion) {
        branch = deletion.branch
        object = deletion.object
        settings = deletion.settings.map(BranchSetting.init(ffi:))
        upstream = deletion.upstream.map { ($0.remote, $0.branch, $0.object) }
    }
}

// MARK: - Undo

extension RepositoryReferences {
    /// 撤销把远端分支 `name` 改名为 `newName`：再把它改回原名，两次推送照旧各带租约。
    ///
    /// 前提是本机还有新名字的远端跟踪分支、没有原名字的；不符时抛出 ``RepositoryUndoError/repositoryChanged``，不连接远端。
    ///
    /// - Parameters:
    ///   - name: 改名前的分支短名。
    ///   - remote: 远端名。
    ///   - newName: 改名后的分支短名。
    public func undoRenameRemoteBranch(
        _ name: String,
        on remote: String,
        to newName: String,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        // Rust 仍按命令执行次序流出进度，由调用方同步转发到活动记录。
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoUndoRenameRemoteBranch(
                runner: ffiRunner,
                name: name,
                remote: remote,
                newName: newName,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 删除本地分支连同它跟踪的远端分支之前，记下撤销要重建的内容。
    ///
    /// - Parameter branch: 本地分支的完整引用名。
    /// - Throws: 有远端上游、本机却没有对应的远端跟踪分支时抛出 ``RepositoryUndoError/repositoryChanged``，这次删除撤销不了。
    public func deletion(of branch: String) async throws -> BranchDeletion {
        let deletion = try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoBranchDeletion(
                runner: ffiRunner,
                branch: branch,
                cancelToken: token
            )
        }

        return BranchDeletion(ffi: deletion)
    }

    /// 撤销连同远端分支一起删除本地分支：先经推送在远端重建分支，再重建本地分支与它的配置段。
    ///
    /// 本地已有同名分支时抛出 ``RepositoryUndoError/repositoryChanged``；本机已知远端有同名分支时抛出
    /// ``ReferenceError/remoteBranchExists(_:remote:)``；推送带租约，远端已有同名分支时由 Git 拒绝。这几种情况本地都不动。
    public func undoDelete(
        _ deletion: BranchDeletion,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        let ffiDeletion = deletion.ffiValue

        // Rust 仍按命令执行次序流出进度，由调用方同步转发到活动记录。
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoUndoDeleteBranch(
                runner: ffiRunner,
                deletion: ffiDeletion,
                sink: sink,
                cancelToken: token
            )
        }
    }
}
