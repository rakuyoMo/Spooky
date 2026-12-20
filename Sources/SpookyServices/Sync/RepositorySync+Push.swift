import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Push

extension RepositorySync {
    /// 显式 refspec 防止 push.default、followTags 或 mirror 改变推送范围；逐条结果记进当前写操作的 ``PushLog``。
    ///
    /// - Parameters:
    ///   - branch: 本地分支的短名。
    ///   - destination: 远端分支的短名。
    ///   - setUpstream: 推送成功后把本地分支的跟踪分支设为这个远端分支。
    ///   - options: 全部标签、子模块与钩子选项。
    ///   - lease: 强推的期望值：远端分支推送前必须仍指向这个提交，空字符串表示远端分支必须不存在；nil 是普通推送。
    public func push(
        branch: String,
        remote: String,
        destination: String,
        setUpstream: Bool,
        options: PushOptions = PushOptions(),
        lease: String? = nil,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws -> [RemoteReferenceUpdate] {
        let ffiOptions = options.ffiValue
        let sink = SyncEventSinkAdapter.makeIfNeeded(onOutput: onOutput)

        let updates = try await withSyncFFI { ffiRunner, token in
            try await syncPush(
                runner: ffiRunner,
                branch: branch,
                remote: remote,
                destination: destination,
                setUpstream: setUpstream,
                options: ffiOptions,
                lease: lease,
                sink: sink,
                cancelToken: token
            )
        }

        return try RemoteReferenceUpdate.mapFFI(updates, context: "push --porcelain")
    }

    /// 计算安全强推对话框的提交数与状态；只读取引用、reflog 与提交图，不改动仓库。
    ///
    /// 改写前的版本取本地分支 reflog 中最近一个不再是当前提交祖先的版本，即 rebase、amend 或 reset 之前的分支末端。
    ///
    /// - Parameters:
    ///   - branch: 本地分支的完整引用名。
    ///   - destination: 远端跟踪分支的完整引用名。
    public func forcePushPreview(
        branch: String,
        destination: String
    ) async throws -> ForcePushPreview {
        let preview = try await withSyncFFI { ffiRunner, token in
            try await syncForcePushPreview(
                runner: ffiRunner,
                branch: branch,
                destination: destination,
                cancelToken: token
            )
        }

        return ForcePushPreview(ffi: preview)
    }

    /// 把任意版本推到远端的指定引用：普通推送，不强推、不推标签与子模块。
    ///
    /// - Parameters:
    ///   - revision: 要推送的分支、标签或提交，推送它指向的提交；推到标签时推送标签对象本身。
    ///   - remote: 远端名。
    ///   - destination: 远端引用；不以 `refs/` 开头时视为分支名。
    ///   - skipHooks: 跳过 pre-push 钩子。
    public func push(
        revision: String,
        remote: String,
        to destination: String,
        skipHooks: Bool = false,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws -> [RemoteReferenceUpdate] {
        let sink = SyncEventSinkAdapter.makeIfNeeded(onOutput: onOutput)

        let updates = try await withSyncFFI { ffiRunner, token in
            try await syncPushRevision(
                runner: ffiRunner,
                revision: revision,
                remote: remote,
                destination: destination,
                skipHooks: skipHooks,
                sink: sink,
                cancelToken: token
            )
        }

        return try RemoteReferenceUpdate.mapFFI(updates, context: "push --porcelain")
    }

    /// 把全部本地分支与标签推到远端；推送前没有上游的本地分支随后跟踪远端上的同名分支，已有上游的不改。
    ///
    /// refspec 只写 `refs/heads/*` 与 `refs/tags/*`，别的远端的跟踪分支不会被推上去。
    /// 上游逐个设置而不用 `--set-upstream`：后者会把已有上游的分支也改成跟踪这个远端。
    ///
    /// - Parameter remote: 远端名；远端跟踪分支按它默认的 fetch refspec 随推送更新，上游指向 `refs/remotes/<远端>/<分支>`。
    public func pushBranchesAndTags(
        to remote: String,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws -> [RemoteReferenceUpdate] {
        let sink = SyncEventSinkAdapter.makeIfNeeded(onOutput: onOutput)

        let updates = try await withSyncFFI { ffiRunner, token in
            try await syncPushBranchesAndTags(
                runner: ffiRunner,
                remote: remote,
                sink: sink,
                cancelToken: token
            )
        }

        return try RemoteReferenceUpdate.mapFFI(updates, context: "push --porcelain")
    }
}
