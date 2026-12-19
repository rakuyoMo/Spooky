import SpookyCoreBindings
import SpookyDomain

// MARK: - Branch Operations

extension RepositoryReferences {
    /// 撤销操作与服务层共用的推送固定选项。
    package static func pushCommand(remote: String) -> [String] {
        referencePushCommand(remote: remote)
    }

    /// 在一个仓库操作里新建分支及附加属性，按要求同时检出。
    public func create(
        name: String,
        startingAt start: String,
        track: Bool,
        checkout: Bool,
        pinned: Bool = false,
        parent: String? = nil
    ) async throws {
        let creation = FfiBranchCreation(
            name: name,
            start: start,
            track: track,
            checkout: checkout,
            pinned: pinned,
            parent: parent
        )

        try await runner.withReferenceFFI { token in
            try await referenceCreateBranch(runner: runner.ffi, creation: creation, cancelToken: token)
        }
    }

    /// 读取一份引用、远端与分支配置快照。
    public func snapshot() async throws -> ReferenceSnapshot {
        let result = try await runner.withReferenceFFI { token in
            try await referenceSnapshot(runner: runner.ffi, cancelToken: token)
        }

        return try ReferenceSnapshot(ffi: result)
    }

    /// 两边都用快照中的哈希查询双向提交数。
    public func divergence(local: String, upstream: String) async throws -> ReferenceDivergence {
        let result = try await runner.withReferenceFFI { token in
            try await referenceDivergence(
                runner: runner.ffi,
                local: local,
                upstream: upstream,
                cancelToken: token
            )
        }

        return ReferenceDivergence(ffi: result)
    }

    /// 查询快照内各本地分支相对其存在的上游的计数。
    public func divergences(in snapshot: ReferenceSnapshot) async throws -> [String: ReferenceDivergence] {
        let result = try await runner.withReferenceFFI { token in
            try await referenceDivergences(
                runner: runner.ffi,
                references: snapshot.references.map(\.ffi),
                metadata: nil,
                cancelToken: token
            )
        }

        return result.mapValues(ReferenceDivergence.init(ffi:))
    }

    /// 查询快照内各本地分支相对其存在的父分支的计数。
    public func parentDivergences(in snapshot: ReferenceSnapshot) async throws -> [String: ReferenceDivergence] {
        let result = try await runner.withReferenceFFI { token in
            try await referenceDivergences(
                runner: runner.ffi,
                references: snapshot.references.map(\.ffi),
                metadata: snapshot.metadata.mapValues(\.ffi),
                cancelToken: token
            )
        }

        return result.mapValues(ReferenceDivergence.init(ffi:))
    }

    /// 与指定基准比较双向提交数与合并预览。
    public func compare(_ branches: [String: String], toBase base: String) async throws -> [String: BranchComparison] {
        let result = try await runner.withReferenceFFI { token in
            try await referenceCompare(runner: runner.ffi, branches: branches, base: base, cancelToken: token)
        }

        return result.mapValues(BranchComparison.init(ffi:))
    }

    /// 查找两个分支顶端的共同祖先。
    public func forkPoint(of branch: String, base: String) async throws -> String? {
        try await runner.withReferenceFFI { token in
            try await referenceForkPoint(runner: runner.ffi, branch: branch, base: base, cancelToken: token)
        }
    }

    /// 校验本地分支短名。
    public func validate(name: String) async throws {
        try await runner.withReferenceFFI { token in
            try await referenceValidateBranch(runner: runner.ffi, name: name, cancelToken: token)
        }
    }

    /// 校验标签短名。
    public func validate(tag name: String) async throws {
        try await runner.withReferenceFFI { token in
            try await referenceValidateTag(runner: runner.ffi, name: name, cancelToken: token)
        }
    }

    /// 校验远端名。
    public func validate(remote name: String) async throws {
        try await runner.withReferenceFFI { token in
            try await referenceValidateRemote(runner: runner.ffi, name: name, cancelToken: token)
        }
    }

    /// 校验 fetch 或 push 的完整 refspec。
    public func validate(refspec: String, push: Bool) async throws {
        try await runner.withReferenceFFI { token in
            try await referenceValidateRefspec(
                runner: runner.ffi,
                refspec: refspec,
                push: push,
                cancelToken: token
            )
        }
    }

    /// 只检出明确指定的本地分支。
    public func checkout(_ branch: String) async throws {
        try await runner.withReferenceFFI { token in
            try await referenceCheckout(runner: runner.ffi, branch: branch, cancelToken: token)
        }
    }

    /// 先核对工作树占用，再设置上游并检出已有分支。
    public func checkout(_ branch: String, tracking upstream: String) async throws {
        try await runner.withReferenceFFI { token in
            try await referenceCheckoutTracking(
                runner: runner.ffi,
                branch: branch,
                upstream: upstream,
                cancelToken: token
            )
        }
    }

    /// 为本地分支设置上游。
    public func setUpstream(_ upstream: String, for branch: String) async throws {
        try await runner.withReferenceFFI { token in
            try await referenceSetUpstream(
                runner: runner.ffi,
                branch: branch,
                upstream: upstream,
                cancelToken: token
            )
        }
    }

    /// 清除本地分支的上游。
    public func unsetUpstream(of branch: String) async throws {
        try await runner.withReferenceFFI { token in
            try await referenceUnsetUpstream(runner: runner.ffi, branch: branch, cancelToken: token)
        }
    }

    /// 重命名分支与引用它的父分支配置。
    public func rename(_ branch: String, to name: String) async throws {
        try await runner.withReferenceFFI { token in
            try await referenceRenameBranch(runner: runner.ffi, branch: branch, name: name, cancelToken: token)
        }
    }

    /// 删除本地分支，按请求保留或跳过未合并保护。
    public func delete(_ references: [String], force: Bool = false) async throws {
        try await runner.withReferenceFFI { token in
            try await referenceDeleteBranches(
                runner: runner.ffi,
                branches: references,
                force: force,
                cancelToken: token
            )
        }
    }

    /// 删本地分支后按需删除其远端上游。
    public func delete(
        _ branch: String,
        force: Bool,
        deletingUpstream: Bool,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withReferenceFFI { token in
            try await referenceDeleteBranchWithUpstream(
                runner: runner.ffi,
                branch: branch,
                force: force,
                deletingUpstream: deletingUpstream,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 把非当前分支快进到它的上游，并转发 Git 输出。
    public func fastForward(
        _ branch: String,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withReferenceFFI { token in
            try await referenceFastForward(runner: runner.ffi, branch: branch, sink: sink, cancelToken: token)
        }
    }

    /// 在一次推送中删除指定远端的多个分支。
    public func deleteRemoteBranches(
        _ branches: [String],
        on remote: String,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withReferenceFFI { token in
            try await referenceDeleteRemoteBranches(
                runner: runner.ffi,
                branches: branches,
                remote: remote,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 通过带租约的推送重命名远端分支。
    public func renameRemoteBranch(
        _ name: String,
        on remote: String,
        to newName: String,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await runner.withReferenceFFI { token in
            try await referenceRenameRemoteBranch(
                runner: runner.ffi,
                name: name,
                remote: remote,
                newName: newName,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 取本地分支在目标远端上的跟踪引用。
    package func remoteUpstream(of branch: String) async throws -> (remote: String, branch: String)? {
        let result = try await runner.withReferenceFFI { token in
            try await referenceRemoteUpstream(runner: runner.ffi, branch: branch, cancelToken: token)
        }

        return result.map { (remote: $0.remote, branch: $0.branch) }
    }

    /// 将起点表达式解析为一个提交哈希。
    public func resolve(_ revision: String) async throws -> String {
        try await runner.withReferenceFFI { token in
            try await referenceResolve(runner: runner.ffi, revision: revision, cancelToken: token)
        }
    }
}
