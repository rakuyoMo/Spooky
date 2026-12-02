import Foundation
import SpookyDomain

// MARK: - Update Branch

extension RepositorySync {
    /// 把父分支的新提交并入一个本地分支：合并父分支，或把分支变基到父分支上。
    ///
    /// 检出、合并或变基持有同一个仓库写锁；工作区不干净时在检出之前就停下，交给自动储藏。
    /// 冲突时留下进行中的合并或变基，由进行中操作的横幅与冲突向导接手。
    ///
    /// - Parameters:
    ///   - branch: 要更新的本地分支的完整引用名；不是当前分支时先检出它。
    ///   - parent: 父分支的完整引用名。
    ///   - rebase: 为 true 时变基到父分支上，否则合并父分支。
    ///   - options: 合并的提交方式与签名校验；变基只使用其中的跳过钩子。
    public func updateBranch(
        _ branch: String,
        from parent: String,
        rebase: Bool,
        options: MergeOptions = MergeOptions(),
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        guard branch.hasPrefix("refs/heads/"), parent.hasPrefix("refs/"), branch != parent else {
            throw RepositoryReadError.invalidQuery
        }

        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)

            let status = try await runner.status()

            guard status.entries.isEmpty else {
                throw RepositorySyncError.dirtyWorkingCopy(rebase: rebase)
            }

            let references = RepositoryReferences(runner: runner)
            let target = try await references.resolve(parent)

            // 更新后 HEAD 停在所选分支上
            if "refs/heads/" + (status.branch.head ?? "") != branch {
                try await references.checkout(branch)
            }

            if rebase {
                try await service.rebaseCurrentBranch(onto: target, skipHooks: options.skipHooks, onOutput: onOutput)
            } else {
                try await service.performMerge(parent, options: options, onOutput: onOutput)
            }
        }
    }
}
