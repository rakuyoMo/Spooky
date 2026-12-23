import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - PullRequestCheckoutError

/// 检出请求时在执行 Git 之前就能判断的失败。
public enum PullRequestCheckoutError: Error, Sendable, Equatable {
    /// 同名的本地分支已存在，但指向别的提交；带上分支名。
    case branchMismatch(String)
}

// MARK: - PullRequestFetchError

/// 取回请求的源分支提交时的失败。
public enum PullRequestFetchError: Error, Sendable, Equatable {
    /// 托管服务已不再保留请求的源分支引用，提交取不回来；带上引用名。
    ///
    /// GitLab 16.6 起默认在请求关闭或合并 14 天后删掉这个引用。
    case headUnavailable(String)
}

// MARK: - RepositoryPullRequests

/// 请求在仓库所在机器上的 Git 动作：取回源分支的提交、确定比较基准与检出成本地分支；服务器仓库都在服务器上执行。
public struct RepositoryPullRequests: Sendable {
    /// 共享的本机或服务器执行器。
    public let runner: GitRunner

    /// 创建服务，不立即执行命令。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 托管服务在目标项目里为请求保留的源分支引用：GitHub 是 `refs/pull/<编号>/head`，GitLab 是 `refs/merge-requests/<编号>/head`；来自 Fork 的请求同样有。
    public static func headReference(of id: PullRequestID) -> String {
        hostingPullRequestHeadReference(
            service: id.instance.service.ffi,
            number: Int64(id.number)
        )
    }

    /// 仓库里是否已有这个提交。
    public func hasCommit(_ sha: String) async throws -> Bool {
        try await withPullRequestFFI { ffiRunner, token in
            try await ffiPrHasCommit(runner: ffiRunner, sha: sha, cancelToken: token)
        }
    }

    /// 比较基准：托管服务给出的合并基准，否则在仓库所在的机器上算出目标分支与源分支的 merge-base；提交不在仓库里时为 nil。
    ///
    /// - Parameters:
    ///   - request: 要比较的请求。
    ///   - remote: 指向目标项目的远端名；托管服务没有给出目标分支的提交时，用它的远端跟踪分支。
    public func comparisonBase(for request: PullRequest, remote: String?) async throws -> String? {
        let mergeBase = request.mergeBase
        let targetBranch = request.target.branch
        let targetSHA = request.target.sha
        let sourceSHA = request.source.sha

        return try await withPullRequestFFI { ffiRunner, token in
            try await ffiPrComparisonBase(
                runner: ffiRunner,
                mergeBase: mergeBase,
                targetBranch: targetBranch,
                targetSha: targetSHA,
                sourceSha: sourceSHA,
                remote: remote,
                cancelToken: token
            )
        }
    }

    /// 从远端取回请求的源分支提交，只写进 FETCH_HEAD，不改动本地与远端跟踪分支。
    ///
    /// 获取失败而远端已没有请求的引用时，抛出 ``PullRequestFetchError/headUnavailable(_:)``；其余失败照原样抛出。
    ///
    /// - Parameters:
    ///   - id: 请求。
    ///   - remote: 指向目标项目的远端名。
    ///   - onOutput: 获取进度。
    public func fetchHead(
        of id: PullRequestID,
        from remote: String,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        let service = id.instance.service.ffi
        let number = Int64(id.number)
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await withPullRequestFFI { ffiRunner, token in
            try await ffiPrFetchHead(
                runner: ffiRunner,
                service: service,
                number: number,
                remote: remote,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 检出请求：先取回源分支的提交；同名本地分支已指向它时直接检出，指向别处时报错；否则新建分支，
    /// 同仓库的请求在远端跟踪分支正好是源分支提交时跟踪它。
    ///
    /// 托管服务不再保留请求的引用时，源分支的提交已在仓库里就照常检出，否则报出取不回来。
    ///
    /// - Parameters:
    ///   - request: 要检出的请求。
    ///   - remote: 指向目标项目的远端名。
    ///   - name: 本地分支名。
    ///   - onOutput: 获取与检出的输出。
    public func checkout(
        _ request: PullRequest,
        remote: String,
        as name: String,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        let service = request.id.instance.service.ffi
        let number = Int64(request.id.number)
        let sourceBranch = request.source.branch
        let sourceSHA = request.source.sha
        let isFromFork = request.isFromFork
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        try await withPullRequestFFI { ffiRunner, token in
            try await ffiPrCheckout(
                runner: ffiRunner,
                service: service,
                number: number,
                sourceBranch: sourceBranch,
                sourceSha: sourceSHA,
                isFromFork: isFromFork,
                remote: remote,
                localName: name,
                sink: sink,
                cancelToken: token
            )
        }
    }

    /// 预览把 `head` 并入 `base` 时的合并与冲突情况，不改动工作树。
    ///
    /// - Parameters:
    ///   - base: 目标基准分支或提交引用。
    ///   - head: 待合并的源分支或提交引用。
    public func previewMerge(base: String, head: String) async throws -> MergePreview {
        let preview = try await withPullRequestFFI { ffiRunner, token in
            try await ffiPrPreviewMerge(
                runner: ffiRunner,
                base: base,
                head: head,
                cancelToken: token
            )
        }

        return MergePreview(ffi: preview)
    }

    /// 确认远端包装器就绪，经协作取消执行请求仓库 FFI 调用并映射错误。
    private func withPullRequestFFI<T: Sendable>(
        _ operation: @escaping @Sendable (FfiGitRunner, FfiCancelToken) async throws -> T
    ) async throws -> T {
        try await runner.remote?.requireBundledWrapper()
        let ffiRunner = runner.ffi

        do {
            return try await withRustCancellation { token in
                try await operation(ffiRunner, token)
            }
        } catch {
            throw RustErrorMapping.mapPullRequestRepositoryError(error)
        }
    }
}
