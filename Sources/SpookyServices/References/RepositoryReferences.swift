import SpookyCoreBindings
import SpookyDomain

// MARK: - RepositoryReferences

/// 供 Swift 调用 Rust 引用服务，保持仓库执行器的事务与认证上下文。
public struct RepositoryReferences: Sendable {
    /// 本机或远端仓库的 Git 执行器。
    public let runner: GitRunner

    /// 创建引用服务，不执行隐式 Git 操作。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 先新建分支并写入置顶与父分支，再检出它；两步在同一个仓库操作里执行。
    ///
    /// 检出被 Git 拒绝时分支保留，抛出 ``ReferenceError/createdBranchCheckoutFailed(_:_:)``；取消与连接失败照常抛出。
    ///
    /// - Parameters:
    ///   - pinned: 是否置顶新分支。
    ///   - parent: 父分支的完整引用名；为 nil 时不设置。
    ///   - beforeCheckout: 分支建好、检出之前执行，如把新建单独记成一步撤销。
    public func createThenCheckOut(
        name: String,
        startingAt start: String,
        track: Bool,
        pinned: Bool = false,
        parent: String? = nil,
        beforeCheckout: (@Sendable (GitRunner) async -> Void)? = nil
    ) async throws {
        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)

            try await service.create(
                name: name,
                startingAt: start,
                track: track,
                checkout: false,
                pinned: pinned,
                parent: parent
            )

            await beforeCheckout?(runner)

            do {
                try await service.checkout("refs/heads/" + name)
            } catch let error as GitError where !error.isCancelled {
                throw ReferenceError.createdBranchCheckoutFailed(name, error)
            }
        }
    }

}

// MARK: - GitRunner

extension GitRunner {
    /// 确认远端包装器可用，等待引用服务完成或协作取消，再将错误转换成 Swift 领域错误。
    func withReferenceFFI<T: Sendable>(
        _ operation: @escaping @Sendable (FfiCancelToken) async throws -> T
    ) async throws -> T {
        try await remote?.requireBundledWrapper()

        do {
            return try await withRustCancellation(operation)
        } catch {
            throw RustErrorMapping.mapReferenceError(error)
        }
    }
}
