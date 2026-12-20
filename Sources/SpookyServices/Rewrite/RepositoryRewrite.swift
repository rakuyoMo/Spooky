import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RepositoryRewrite

/// 反转、摘取、重置、检出版本、变基到别处与交互式变基；写入都经 Git 在仓库所在的机器上执行。
public struct RepositoryRewrite: Sendable {
    /// 目标仓库的执行器。
    let runner: GitRunner

    /// 创建在指定仓库上执行改写操作的实例。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 从新到旧排列的提交里，能找到目标的 `fixup!`、`squash!`、`amend!` 提交有几个；与 Autosquash 的判断相同。
    public static func autosquashCommitCount(in history: [HistoryCommit]) -> Int {
        let commits = history.map { FfiAutosquashCommit(id: $0.id, subject: $0.subject) }
        return Int(ffiRewriteAutosquashCommitCount(commits: commits))
    }

    /// 按给定顺序读取提交的元信息，供对话框显示标题与判断合并提交。
    public func commits(_ ids: [String]) async throws -> [HistoryCommit] {
        guard !ids.isEmpty else {
            return []
        }

        let items = try await withRewriteFFI { ffiRunner, token in
            try await ffiRewriteCommits(runner: ffiRunner, ids: ids, cancelToken: token)
        }

        return items.map(HistoryCommit.init(ffi:))
    }

    /// 在当前 HEAD 上生成抵消所给提交的提交；多个提交按给定顺序反转，信息使用 Git 生成的默认文字。
    public func revert(
        _ commits: [String],
        options: PickOptions,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        let ffiOptions = options.ffiValue

        // Rust 仍按命令执行次序流出进度，由调用方同步转发到活动记录。
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await withRewriteFFI { ffiRunner, token in
            try await ffiRewriteRevert(
                runner: ffiRunner,
                commits: commits,
                options: ffiOptions,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 把所给提交的改动按给定顺序应用到当前 HEAD。
    public func cherryPick(
        _ commits: [String],
        options: PickOptions,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        let ffiOptions = options.ffiValue

        // Rust 仍按命令执行次序流出进度，由调用方同步转发到活动记录。
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await withRewriteFFI { ffiRunner, token in
            try await ffiRewriteCherryPick(
                runner: ffiRunner,
                commits: commits,
                options: ffiOptions,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 只把一个提交里一个文件的改动套用到工作区，不改暂存区；套用不上时整体失败，工作区保持不变。
    ///
    /// 改动取自这个提交与它的第一个父提交之间，根提交取整个文件；重命名的文件连同原路径一起取出。
    /// 补丁在仓库所在的机器上生成并应用，Git 的原始输出保留在错误里。
    ///
    /// - Parameters:
    ///   - path: 文件在这个提交里的路径。
    ///   - originalPath: 重命名前的路径；没有重命名时为 nil。
    ///   - commit: 提交的完整哈希。
    public func cherryPick(path: String, originalPath: String?, from commit: String) async throws {
        try await withRewriteFFI { ffiRunner, token in
            try await ffiRewriteCherryPickFile(
                runner: ffiRunner,
                path: path,
                originalPath: originalPath,
                commit: commit,
                cancelToken: token
            )
        }
    }

    /// 把 HEAD 重置到指定版本；版本先解析成提交，末尾的 `--` 让 Git 不把它当作路径。
    public func reset(to revision: String, mode: ResetMode) async throws {
        let ffiMode = mode.ffiValue

        try await withRewriteFFI { ffiRunner, token in
            try await ffiRewriteReset(
                runner: ffiRunner,
                revision: revision,
                mode: ffiMode,
                cancelToken: token
            )
        }
    }

    /// 重置后离开当前分支的提交，从新到旧，最多 `limit` 个；目标在 HEAD 之后时为空。
    public func commitsLeaving(to revision: String, limit: Int = 100) async throws -> [HistoryCommit] {
        guard let boundedLimit = UInt64(exactly: limit) else {
            throw RepositoryReadError.invalidQuery
        }

        let items = try await withRewriteFFI { ffiRunner, token in
            try await ffiRewriteCommitsLeaving(
                runner: ffiRunner,
                revision: revision,
                limit: boundedLimit,
                cancelToken: token
            )
        }

        return items.map(HistoryCommit.init(ffi:))
    }

    /// 判断检出的去向：完整的本地分支引用或本地分支名切换分支，其余版本解析成提交后分离 HEAD。
    public func checkoutTarget(for revision: String) async throws -> CheckoutTarget {
        let target = try await withRewriteFFI { ffiRunner, token in
            try await ffiRewriteCheckoutTarget(
                runner: ffiRunner,
                revision: revision,
                cancelToken: token
            )
        }

        return CheckoutTarget(ffi: target)
    }

    /// 检出任意版本：本地分支照常切换，其余版本分离 HEAD；判断与切换在同一个写事务里完成。
    public func checkout(revision: String) async throws {
        try await withRewriteFFI { ffiRunner, token in
            try await ffiRewriteCheckout(
                runner: ffiRunner,
                revision: revision,
                cancelToken: token
            )
        }
    }

    /// 把当前分支上不在 `currentBase` 里的提交重放到 `newBase` 之上（`rebase --onto`）。
    ///
    /// - Parameters:
    ///   - newBase: 新的基点。
    ///   - currentBase: 当前的基点，它之后的提交会被移走。
    ///   - skipHooks: 跳过 pre-rebase 钩子。
    public func rebase(
        onto newBase: String,
        from currentBase: String,
        skipHooks: Bool,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        // Rust 仍按命令执行次序流出进度，由调用方同步转发到活动记录。
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await withRewriteFFI { ffiRunner, token in
            try await ffiRewriteRebase(
                runner: ffiRunner,
                onto: newBase,
                from: currentBase,
                skipHooks: skipHooks,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 变基到别处会移动的提交（当前基点之后、HEAD 之前），最多 `limit` 个，并标出已推送与已并入其它分支的。
    public func rebasePreview(from currentBase: String, limit: Int = 200) async throws -> RewriteImpact {
        guard let boundedLimit = UInt64(exactly: limit) else {
            throw RepositoryReadError.invalidQuery
        }

        let impact = try await withRewriteFFI { ffiRunner, token in
            try await ffiRewriteRebasePreview(
                runner: ffiRunner,
                from: currentBase,
                limit: boundedLimit,
                cancelToken: token
            )
        }

        return RewriteImpact(ffi: impact)
    }

    /// 读取会被改写的范围并算好 todo：HEAD 必须已有提交，所选提交都在 HEAD 的同一条历史线上，范围里没有合并提交。
    public func plan(_ action: RewriteAction) async throws -> RewritePlan {
        let ffiAction = action.ffiValue

        let ffiPlan = try await withRewriteFFI { ffiRunner, token in
            try await ffiRewritePlan(
                runner: ffiRunner,
                action: ffiAction,
                cancelToken: token
            )
        }

        return RewritePlan(ffi: ffiPlan)
    }

    /// 按计划执行交互式变基；HEAD 在计划之后被移动过，或 Git 给出的提交序列与计划不一致时，不改写任何提交。
    ///
    /// - Parameter skipHooks: 跳过 pre-rebase 钩子，变基到别处的对话框提供这个选项。
    public func perform(
        _ plan: RewritePlan,
        skipHooks: Bool = false,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        let ffiPlan = plan.ffiValue

        // Rust 仍按命令执行次序流出进度，由调用方同步转发到活动记录。
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await withRewriteFFI { ffiRunner, token in
            try await ffiRewritePerform(
                runner: ffiRunner,
                plan: ffiPlan,
                skipHooks: skipHooks,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 计划执行完后，改信息的提交或压缩合成的提交的新哈希；其余动作为 nil。
    public func rewrittenCommit(of plan: RewritePlan) async throws -> String? {
        let ffiPlan = plan.ffiValue

        return try await withRewriteFFI { ffiRunner, token in
            try await ffiRewriteRewrittenCommit(
                runner: ffiRunner,
                plan: ffiPlan,
                cancelToken: token
            )
        }
    }

    /// 把版本解析成一个提交；`--end-of-options` 阻止输入被当成 Git 选项。
    package func resolve(_ revision: String) async throws -> String {
        try await withRewriteFFI { ffiRunner, token in
            try await ffiRewriteResolve(
                runner: ffiRunner,
                revision: revision,
                cancelToken: token
            )
        }
    }

    /// 确认远端包装器就绪，经协作取消执行历史改写 FFI 调用，并统一转换服务层错误。
    private func withRewriteFFI<T: Sendable>(
        _ operation: @escaping @Sendable (FfiGitRunner, FfiCancelToken) async throws -> T
    ) async throws -> T {
        try await runner.remote?.requireBundledWrapper()
        let ffiRunner = runner.ffi

        do {
            return try await withRustCancellation { token in
                try await operation(ffiRunner, token)
            }
        } catch {
            throw RustErrorMapping.mapRewriteError(error)
        }
    }
}
