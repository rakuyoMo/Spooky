import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Rebase & Sync

extension RepositorySync {
    /// 把当前分支变基到所选版本之上；开始前核对当前分支与工作区，冲突时留下进行中的变基。
    ///
    /// - Parameters:
    ///   - revision: 变基的目标，可以是分支、标签或提交。
    ///   - skipHooks: 跳过 pre-rebase 钩子。
    public func rebase(
        onto revision: String,
        skipHooks: Bool = false,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        let sink = SyncEventSinkAdapter.makeIfNeeded(onOutput: onOutput)

        try await withSyncFFI { ffiRunner, token in
            try await syncRebase(
                runner: ffiRunner,
                onto: revision,
                skipHooks: skipHooks,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 依次获取远端、拉取所选远端分支、再推回同一个远端分支，三步持有同一个仓库写锁。
    ///
    /// 任何一步失败都停在这一步并抛出它的错误，后面的步骤不再执行；每一步开始前先调用 `onStep`。
    ///
    /// - Parameters:
    ///   - remote: 远端名。
    ///   - branch: 远端上的完整分支引用名，如 `refs/heads/main`。
    public func sync(
        remote: String,
        branch: String,
        options: SyncOptions = SyncOptions(),
        onStep: @escaping @Sendable (SyncStep) async -> Void = { _ in },
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        let ffiOptions = options.ffiValue
        let sink = SyncEventSinkAdapter(onStep: onStep, onOutput: onOutput)

        try await withSyncFFI { ffiRunner, token in
            try await syncSync(
                runner: ffiRunner,
                remote: remote,
                branch: branch,
                options: ffiOptions,
                sink: sink,
                cancelToken: token
            )
        }
    }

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
        let ffiOptions = options.ffiValue
        let sink = SyncEventSinkAdapter.makeIfNeeded(onOutput: onOutput)

        try await withSyncFFI { ffiRunner, token in
            try await syncUpdateBranch(
                runner: ffiRunner,
                branch: branch,
                parent: parent,
                rebase: rebase,
                options: ffiOptions,
                sink: sink,
                cancelToken: token
            )
        }
    }
}
