import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - SVNPublishPlan

/// 确认框看到的目标与提交范围，轮到发布时按整个快照比对。
public struct SVNPublishPlan: Codable, Equatable, Sendable {
    /// 实际发布的 SVN URL，已经去除用户名。
    public let url: String

    /// git-svn 配置的远端名称。
    let remote: String

    /// 发布前选中远端的根地址，用于确认事后仍在查询同一个仓库。
    let remoteURL: String

    /// 当前分支的完整引用。
    let branch: String

    /// 对应的 SVN 跟踪引用。
    let reference: String

    /// 发布路径使用的配置映射，用于确认回读仍从同一路径获取修订。
    let mappings: [SVNRemote.Mapping]

    /// 本地待发布范围的 SVN 起点。
    let base: String

    /// 按发布顺序排列的本地提交。
    let commits: [String]

    /// 确认框展示的提交数。
    public var count: Int { commits.count }

    /// 转换为 Rust FFI SVN 发布计划记录。
    package var ffiValue: FfiSvnPublishPlan {
        FfiSvnPublishPlan(
            url: url,
            remote: remote,

            // swiftformat:disable:next acronyms
            remoteUrl: remoteURL,
            branch: branch,
            reference: reference,
            mappings: mappings.map(\.ffiValue),
            base: base,
            commits: commits
        )
    }

    /// 构造 SVN 发布确认计划。
    package init(
        url: String,
        remote: String,
        remoteURL: String,
        branch: String,
        reference: String,
        mappings: [SVNRemote.Mapping],
        base: String,
        commits: [String]
    ) {
        self.url = url
        self.remote = remote
        self.remoteURL = remoteURL
        self.branch = branch
        self.reference = reference
        self.mappings = mappings
        self.base = base
        self.commits = commits
    }

    /// 从 Rust FFI SVN 发布计划记录构造服务模型。
    package init(ffi plan: FfiSvnPublishPlan) {
        self.init(
            url: plan.url,
            remote: plan.remote,

            // swiftformat:disable:next acronyms
            remoteURL: plan.remoteUrl,
            branch: plan.branch,
            reference: plan.reference,
            mappings: plan.mappings.map(SVNRemote.Mapping.init(ffi:)),
            base: plan.base,
            commits: plan.commits
        )
    }
}

// MARK: - SVNPublishResult

/// 发布后从 SVN 跟踪历史中核对的结果。
public struct SVNPublishResult: Sendable {
    /// 与本次发布内容一致、由 SVN 回读确认的修订号。
    public let revisions: [Int]

    /// 核实仍待发布的提交数；无法确认时为 nil。
    public let remaining: Int?

    /// 构造发布回读核对结果。
    package init(revisions: [Int], remaining: Int?) {
        self.revisions = revisions
        self.remaining = remaining
    }

    /// 从 Rust FFI 发布核对结果记录构造服务模型。
    package init(ffi result: FfiSvnPublishResult) {
        self.init(
            revisions: result.revisions.map(Int.init),
            remaining: result.remaining.map(Int.init)
        )
    }
}

// MARK: - Domain FFI Conversions

extension SVNRemote.Mapping {
    /// 转换为 Rust FFI SVN 映射记录。
    package var ffiValue: FfiSvnMapping {
        FfiSvnMapping(path: path, reference: reference)
    }

    /// 从 Rust FFI SVN 映射记录构造领域模型。
    package init(ffi mapping: FfiSvnMapping) {
        self.init(path: mapping.path, reference: mapping.reference)
    }
}

extension SVNRemote {
    /// 从 Rust FFI SVN 远端记录构造领域模型。
    package init(ffi remote: FfiSvnRemote) {
        self.init(
            id: remote.id,
            url: remote.url,
            mappings: remote.mappings.map(Mapping.init(ffi:)),
            trackedReferences: Set(remote.trackedReferences)
        )
    }
}
