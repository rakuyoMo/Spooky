import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RepositorySummary

/// 仓库管理详情区显示的仓库概况：当前分支、最后一次提交、提交人与签名密钥、描述与远端。
public struct RepositorySummary: Sendable, Equatable {
    /// 一个提交人：姓名与邮箱。
    public struct Identity: Sendable, Equatable {
        /// 姓名。
        public let name: String

        /// 邮箱。
        public let email: String

        /// 创建提交人身份。
        public init(name: String, email: String) {
            self.name = name
            self.email = email
        }

        /// 从 Rust FFI 提交人身份记录构造服务模型。
        package init(ffi identity: FfiRepositorySummaryIdentity) {
            self.init(name: identity.name, email: identity.email)
        }
    }

    /// HEAD 指向的提交的标题与提交时间。
    public struct Commit: Sendable, Equatable {
        /// 提交标题。
        public let subject: String

        /// 提交时间。
        public let date: Date

        /// 创建提交摘要。
        public init(subject: String, date: Date) {
            self.subject = subject
            self.date = date
        }

        /// 从 Rust FFI 提交摘要记录构造服务模型。
        package init(ffi commit: FfiRepositorySummaryCommit) {
            self.init(
                subject: commit.subject,
                date: Date(timeIntervalSince1970: TimeInterval(commit.timestampSecs))
            )
        }
    }

    /// 当前分支的短名；分离 HEAD 时为 nil。未出生的分支同样有名字。
    public let branch: String?

    /// HEAD 指向的提交；仓库还没有提交时为 nil。
    public let lastCommit: Commit?

    /// Git 提交时实际使用的提交人；身份无法确定时为 nil。
    public let committer: Identity?

    /// 仓库本地配置里是否写了 `user.name` 或 `user.email`。
    public let hasRepositoryIdentity: Bool

    /// 提交时生效的 `user.signingkey`，把当前身份存为档案时一并带上；没有配置时为 nil。
    public let signingKey: String?

    /// `description` 文件的内容；文件不存在时为 nil。
    public let description: String?

    /// 仓库的远端，按远端名排序。
    public let remotes: [RemoteConfiguration]

    /// 创建仓库概况快照。
    public init(
        branch: String?,
        lastCommit: Commit?,
        committer: Identity?,
        hasRepositoryIdentity: Bool,
        signingKey: String?,
        description: String?,
        remotes: [RemoteConfiguration]
    ) {
        self.branch = branch
        self.lastCommit = lastCommit
        self.committer = committer
        self.hasRepositoryIdentity = hasRepositoryIdentity
        self.signingKey = signingKey
        self.description = description
        self.remotes = remotes
    }

    /// 从 Rust FFI 仓库概况记录构造服务模型。
    package init(ffi summary: FfiRepositorySummary) {
        self.init(
            branch: summary.branch,
            lastCommit: summary.lastCommit.map(Commit.init(ffi:)),
            committer: summary.committer.map(Identity.init(ffi:)),
            hasRepositoryIdentity: summary.hasRepositoryIdentity,
            signingKey: summary.signingKey,
            description: summary.description,
            remotes: summary.remotes.map { value in
                var configuration = RemoteConfiguration(name: value.name)
                configuration.urls = value.urls

                // swiftformat:disable:next acronyms
                configuration.pushURLs = value.pushUrls
                configuration.fetchRefspecs = value.fetchRefspecs
                configuration.pushRefspecs = value.pushRefspecs
                configuration.skipsFetchAll = value.skipsFetchAll
                return configuration
            }
        )
    }
}

// MARK: - Reading

extension GitRunner {
    /// 读取仓库概况；几项互不依赖的读取由 Rust 核心并发执行，服务器仓库都经同一条主连接。
    public func repositorySummary() async throws -> RepositorySummary {
        let value = try await withSummaryFFI { ffiRunner, token in
            try await ffiRepositorySummary(runner: ffiRunner, cancelToken: token)
        }

        return RepositorySummary(ffi: value)
    }

    /// 读取 `description` 文件；不存在时为 nil。服务器仓库由 B 上的包装器读取。
    public func repositoryDescription() async throws -> String? {
        try await withSummaryFFI { ffiRunner, token in
            try await ffiRepositoryDescription(runner: ffiRunner, cancelToken: token)
        }
    }

    /// 改写 `description` 文件的内容；文件不存在时新建。服务器仓库由 B 上的包装器写入。
    public func setRepositoryDescription(_ text: String) async throws {
        try await withSummaryFFI { ffiRunner, token in
            try await ffiSetRepositoryDescription(
                runner: ffiRunner,
                text: text,
                cancelToken: token
            )
        }
    }

    /// 确认远端包装器就绪，经协作取消执行仓库概况 FFI 调用，并统一转换服务层错误。
    private func withSummaryFFI<T: Sendable>(
        _ operation: @escaping @Sendable (FfiGitRunner, FfiCancelToken) async throws -> T
    ) async throws -> T {
        try await remote?.requireBundledWrapper()
        let ffiRunner = ffi

        do {
            return try await withRustCancellation { token in
                try await operation(ffiRunner, token)
            }
        } catch {
            throw RustErrorMapping.mapRepositorySummaryError(error)
        }
    }
}
