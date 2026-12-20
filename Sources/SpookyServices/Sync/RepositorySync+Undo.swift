import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - BranchPublication

/// 发布分支之前记下的内容，撤销发布时据此在远端删掉分支，并把本地分支的配置段换回发布前。
public struct BranchPublication: Sendable, Equatable {
    /// 本地分支的短名。
    package let branch: String

    /// 远端名。
    package let remote: String

    /// 远端上的分支短名。
    package let destination: String

    /// 发布的提交；撤销时远端分支必须仍指向它。
    package let commit: String

    /// 发布时让本地分支跟踪推上去的远端分支。
    package let setsUpstream: Bool

    /// 发布前本地分支的配置段，按配置文件中的顺序。
    package let branchSettings: [BranchSetting]

    /// 转换为 Rust FFI 分支发布记录。
    package var ffiValue: FfiBranchPublication {
        FfiBranchPublication(
            branch: branch,
            remote: remote,
            destination: destination,
            commit: commit,
            setsUpstream: setsUpstream,
            branchSettings: branchSettings.map(\.ffiValue)
        )
    }

    /// 从 Rust FFI 分支发布记录构造服务模型。
    package init(ffi publication: FfiBranchPublication) {
        branch = publication.branch
        remote = publication.remote
        destination = publication.destination
        commit = publication.commit
        setsUpstream = publication.setsUpstream
        branchSettings = publication.branchSettings.map(BranchSetting.init(ffi:))
    }
}

// MARK: - Undo

extension RepositorySync {
    /// 发布分支之前读出撤销要用的内容：要推的提交与本地分支的配置段，只读本机，不连接远端。
    ///
    /// 推送是否新建了远端分支由这次推送的逐条结果判断，见 ``PushLog``。
    ///
    /// - Parameters:
    ///   - branch: 本地分支的短名。
    ///   - remote: 远端名。
    ///   - destination: 远端上的分支短名。
    ///   - setsUpstream: 发布后是否让本地分支跟踪推上去的远端分支。
    public func publication(
        of branch: String,
        to remote: String,
        as destination: String,
        setsUpstream: Bool
    ) async throws -> BranchPublication {
        let publication = try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoBranchPublication(
                runner: ffiRunner,
                branch: branch,
                remote: remote,
                destination: destination,
                setsUpstream: setsUpstream,
                cancelToken: token
            )
        }

        return BranchPublication(ffi: publication)
    }

    /// 撤销发布分支：在远端删掉它，远端分支必须仍指向发布的提交，被别人推进过时推送被拒绝，原样报错；
    /// 发布时建立了跟踪、本地分支现在仍跟踪它时，再把配置段换回发布前。
    ///
    /// 前提是这个远端还在，且要换回的配置段除跟踪设置外没有改动；不符时抛出 ``RepositoryUndoError/repositoryChanged``，不连接远端。
    ///
    /// - Parameter publication: 由 ``publication(of:to:as:setsUpstream:)`` 读出的内容。
    public func undoPublish(
        _ publication: BranchPublication,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        let ffiPublication = publication.ffiValue

        // Rust 仍按命令执行次序流出进度，由调用方同步转发到活动记录。
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withUndoFFI { ffiRunner, token in
            try await ffiUndoUndoPublishBranch(
                runner: ffiRunner,
                publication: ffiPublication,
                sink: sink,
                cancelToken: token
            )
        }
    }
}
