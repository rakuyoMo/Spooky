import Foundation
import SpookyDomain

// MARK: - Publishing

extension RepositorySVN {
    /// 生成发布确认所用的实际目标及按顺序排列的待发布提交。
    public func planPublish(to remote: String) async throws -> SVNPublishPlan {
        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)
            try await SVNCommand.requireAvailable(runner)
            guard try await service.pendingPublish() == nil else { throw SVNFailure.pending }

            return try await service.inspectPublish(to: remote).plan
        }
    }

    /// 再次核对确认范围，在网络写入前保存计划，结束、失败或取消后都回读 SVN。
    public func publish(
        _ confirmed: SVNPublishPlan,
        onVerification: @escaping @Sendable (SVNPublishResult) -> Void
    ) async throws {
        try await publishTransaction { service in
            guard try await service.pendingPublish() == nil else { throw SVNFailure.pending }
            try await service.fetch(confirmed.remote)
            let (actual, commandURL) = try await service.inspectPublish(to: confirmed.remote)
            guard actual == confirmed else { throw SVNFailure.target }

            let pending = try await service.beginPublish(actual)

            do {
                // 显式使用本轮确认的 URL，防止 Git 在启动后按改动过的配置重新选择发布目标。
                _ = try await SVNCommand.run(
                    ["dcommit", "--commit-url=" + commandURL],
                    using: service.runner,
                    outputMode: .streamed
                )
            } catch {
                // 等子进程回收后单独查询，当前写任务被取消也不能跳过核对。
                let cancelled = error is CancellationError
                let result = await Task.detached {
                    try? await service.verify(pending, mayHaveInFlightRevision: cancelled)
                }.value
                onVerification(result ?? SVNPublishResult(revisions: [], remaining: nil))
                throw error
            }

            let result = try? await service.verify(pending)
            onVerification(result ?? SVNPublishResult(revisions: [], remaining: nil))
            guard result?.remaining == 0 else { throw SVNFailure.pending }
        }
    }

    /// 重试回读上一次发布并核对本地剩余提交。未核实前保留发布记录。
    public func verifyPublish(on remote: String) async throws -> SVNPublishResult {
        try await publishTransaction { service in
            try await SVNCommand.requireAvailable(service.runner)
            guard let pending = try await service.pendingPublish(), pending.plan.remote == remote else {
                throw SVNFailure.pending
            }

            return try await service.verify(pending)
        }
    }
}

// MARK: - Private

extension RepositorySVN {
    /// 确认 Git 实际选中的发布 URL、完整线性范围与跟踪引用。
    private func inspectPublish(to remote: String) async throws -> (plan: SVNPublishPlan, commandURL: String) {
        let branch = try await cleanBranch()
        let upstream = try await upstream(for: remote)
        let configured = try await configuredRemote(remote)
        let result = try await SVNCommand.run(["dcommit", "--dry-run"], using: runner)
        let preview = try Self.parsePublishPreview(result.standardOutput)

        // 只有发布与回读指向同一个 SVN 路径时，才能按跟踪引用核对服务器实际收到的修订。
        guard
            let commandURL = SVNCommand.url(preview.url),
            SVNCommand.url(commandURL, forDisplay: true) == upstream.url
        else { throw SVNFailure.target }
        guard let first = preview.commits.first else { throw SVNFailure.empty }

        let base = try await objectID(first + "^1")
        guard try await objectID(upstream.reference) == base else { throw SVNFailure.behind }

        let range = try await commits(from: base, to: "HEAD")
        guard range == preview.commits else { throw SVNFailure.history }

        var previousTree = try await objectID(base + "^{tree}")
        for commit in range {
            let tree = try await objectID(commit + "^{tree}")
            guard tree != previousTree else { throw SVNFailure.history }
            previousTree = tree
        }

        let plan = SVNPublishPlan(
            url: upstream.url,
            remote: remote,
            remoteURL: configured.url,
            branch: branch,
            reference: upstream.reference,
            mappings: configured.mappings.filter { $0.contains(upstream.reference) },
            base: base,
            commits: range
        )
        return (plan, commandURL)
    }

    /// 串行同一共用 Git 目录里的发布与核对，并占住当前工作树的写入事务。
    private func publishTransaction<T: Sendable>(
        _ action: @Sendable (Self) async throws -> T
    ) async throws -> T {
        guard runner.location.host == nil else { throw SVNFailure.target }

        let data = try await runner.run(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        let path = String(decoding: data, as: UTF8.self).dropLast()
        let common = GitRunner(location: .local(path: String(path)), transport: runner.transport)

        return try await common.writeTransaction { _ in
            try await runner.writeTransaction { runner in
                try await action(Self(runner: runner))
            }
        }
    }

}

// MARK: - Pending Publish

extension RepositorySVN {
    /// 把确认范围写成 Git 对象，再以比较并交换独占待核对引用。硬退出后仍可安全重读。
    private func beginPublish(_ plan: SVNPublishPlan) async throws -> PendingSVNPublish {
        let data = try JSONEncoder().encode(plan)
        let written = try await runner.run(["hash-object", "-w", "--stdin"], input: data)
        let hash = String(decoding: written, as: UTF8.self).trimmingCharacters(in: .newlines)
        guard GitObjectID.isValid(hash) else { throw SVNFailure.pending }

        _ = try await runner.run(["update-ref", PendingSVNPublish.ref, hash, ""])
        return PendingSVNPublish(object: hash, plan: plan)
    }

    /// 读取并校验中断记录；记录异常时同样拦住下一次发布。
    func pendingPublish() async throws -> PendingSVNPublish? {
        let result = try await runner.execute(
            ["rev-parse", "--verify", "--quiet", PendingSVNPublish.ref],
            acceptedExitCodes: [0, 1]
        )
        guard result.exitCode == 0 else { return nil }

        let hash = String(decoding: result.standardOutput, as: UTF8.self).trimmingCharacters(in: .newlines)
        guard GitObjectID.isValid(hash) else { throw SVNFailure.pending }

        let data = try await runner.run(["cat-file", "blob", hash])
        let plan = try? JSONDecoder().decode(SVNPublishPlan.self, from: data)
        guard
            let plan, plan.branch.hasPrefix("refs/heads/"), plan.reference.hasPrefix("refs/"),
            GitObjectID.isValid(plan.base), !plan.commits.isEmpty,
            plan.commits.allSatisfy({ GitObjectID.isValid($0) }),
            SVNCommand.url(plan.url, forDisplay: true) == plan.url
        else { throw SVNFailure.pending }

        return PendingSVNPublish(object: hash, plan: plan)
    }

    /// 从原发布路径刷新跟踪引用，以连续的 SVN 修订、树与提交信息确认发布前缀。
    private func verify(
        _ pending: PendingSVNPublish,
        mayHaveInFlightRevision: Bool = false
    ) async throws -> SVNPublishResult {
        let plan = pending.plan
        let remote = try await configuredRemote(plan.remote)
        guard
            remote.url == plan.remoteURL,
            remote.mappings.filter({ $0.contains(plan.reference) }) == plan.mappings
        else {
            throw SVNFailure.target
        }

        _ = try await SVNCommand.run(["fetch", "--no-checkout", "--", plan.remote], using: runner, outputMode: .streamed)
        let tip = try await objectID(plan.reference)
        let imported = try await commits(from: plan.base, to: tip)
        var revisions: [Int] = []
        var parent = plan.base

        // 连续前缀之外出现其它服务器提交时，仍显示已核实的修订，但保留待核对状态。
        for (remoteCommit, localCommit) in zip(imported, plan.commits) {
            let incoming = try await snapshot(remoteCommit)
            let outgoing = try await snapshot(localCommit)
            guard
                incoming.parent == parent,
                let metadata = incoming.metadata,
                metadata.url == plan.url,
                incoming.tree == outgoing.tree,
                incoming.message == outgoing.message
            else { return SVNPublishResult(revisions: revisions, remaining: nil) }

            revisions.append(metadata.revision)
            parent = remoteCommit
        }

        let leftover = plan.commits.dropFirst(revisions.count)

        // 进程取消时服务器可能仍在处理一笔事务。已确认的前缀可展示，剩余范围等再次回读。
        if mayHaveInFlightRevision, !leftover.isEmpty {
            return SVNPublishResult(revisions: revisions, remaining: nil)
        }

        let remaining = SVNPublishResult(revisions: revisions, remaining: leftover.count)
        guard try await currentBranch() == plan.branch else { return remaining }

        // 只有当前分支从已确认的修订继续，且剩余提交逐笔与原计划相同，才解除重试门闩。
        guard
            let local = try? await commits(from: parent, to: "HEAD"),
            local.count == leftover.count,
            try await objectID("HEAD") == (local.last ?? parent)
        else {
            return remaining
        }

        for (actual, original) in zip(local, leftover) {
            let current = try await snapshot(actual)
            let previous = try await snapshot(original)
            guard current.tree == previous.tree, current.message == previous.message else { return remaining }
        }

        _ = try await runner.run(["update-ref", "-d", PendingSVNPublish.ref, pending.object])
        return remaining
    }

    /// 核对发布状态只依赖 Git 对象标识，拒绝意外格式及多个对象。
    private func objectID(_ revision: String) async throws -> String {
        let output = try await runner.run(["rev-parse", "--verify", "--end-of-options", revision])
        let hash = String(decoding: output, as: UTF8.self).trimmingCharacters(in: .newlines)
        guard GitObjectID.isValid(hash) else { throw SVNFailure.target }
        return hash
    }

    /// 读取无合并的完整范围，方便逐笔比对与 Git SVN 实际要发布的顺序。
    private func commits(from base: String, to tip: String) async throws -> [String] {
        let range = base + ".." + tip
        let output = try await runner.run(["rev-list", "--reverse", "--parents", range, "--"])
        let lines = String(decoding: output, as: UTF8.self).split(separator: "\n")
        var parent = base

        return try lines.map { line in
            let columns = line.split(separator: " ")
            guard columns.count == 2, columns[1] == parent, GitObjectID.isValid(String(columns[0])) else {
                throw SVNFailure.history
            }

            parent = String(columns[0])
            return parent
        }
    }

    /// 读取用于回读比对的树、父提交及信息，把 git-svn 增补的修订尾注单独解析。
    private func snapshot(_ commit: String) async throws -> CommitSnapshot {
        let data = try await runner.run(["show", "-s", "--format=%T%x00%P%x00%B", commit, "--"])
        let fields = data.split(separator: 0, maxSplits: 2, omittingEmptySubsequences: false)
        guard fields.count == 3 else { throw SVNFailure.pending }

        let message = String(decoding: fields[2], as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
        let lines = message.components(separatedBy: "\n")
        let trailer = lines.last?.wholeMatch(of: /^git-svn-id: (.+)@(\d+) [0-9a-fA-F-]+$/)
        let metadata = trailer.flatMap { match in
            SVNCommand.url(String(match.1), forDisplay: true).flatMap { url in
                Int(match.2).map { (url: url, revision: $0) }
            }
        }
        let normalized = metadata == nil ? message : lines.dropLast().joined(separator: "\n")

        return CommitSnapshot(
            tree: String(decoding: fields[0], as: UTF8.self),
            parent: String(decoding: fields[1], as: UTF8.self),
            message: normalized.trimmingCharacters(in: .whitespacesAndNewlines),
            metadata: metadata
        )
    }
}

// MARK: - CommitSnapshot

// MARK: - Helpers

extension RepositorySVN {
    /// 解析 dry-run 声明的实际 URL 和提交；格式不明时拒绝写入。
    static func parsePublishPreview(_ data: Data) throws -> (url: String, commits: [String]) {
        let lines = String(decoding: data, as: UTF8.self).split(separator: "\n")
        let prefix = "Committing to "
        let targets = lines.filter { $0.hasPrefix(prefix) }
        guard targets.count == 1, let target = targets.first, target.hasSuffix(" ...") else {
            throw SVNFailure.target
        }

        let url = String(target.dropFirst(prefix.count).dropLast(" ...".count))
        let commits = try lines.filter { $0.hasPrefix("diff-tree ") }.map { line in
            let fields = line.split(separator: " ")
            guard fields.count == 3, GitObjectID.isValid(String(fields[2])), fields[1] == fields[2] + "~1" else {
                throw SVNFailure.target
            }

            return String(fields[2])
        }
        return (url, commits)
    }
}

// MARK: - CommitSnapshot

/// 核对 SVN 修订和 Git 提交时比较的内容。
private struct CommitSnapshot {
    /// 工作树的 Git 对象标识。
    let tree: String

    /// SVN 修订对应 Git 提交的父对象。
    let parent: String

    /// 去掉 git-svn 尾注后的提交信息。
    let message: String

    /// SVN 路径及修订号。
    let metadata: (url: String, revision: Int)?
}
