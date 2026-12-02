import Foundation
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
}

// MARK: - SVNPublishResult

/// 发布后从 SVN 跟踪历史中核对的结果。
public struct SVNPublishResult: Sendable {
    /// 与本次发布内容一致、由 SVN 回读确认的修订号。
    public let revisions: [Int]

    /// 核实仍待发布的提交数；无法确认时为 nil。
    public let remaining: Int?
}

// MARK: - PendingSVNPublish

/// 发布中断后用于核对的 Git 引用及其内容标识。
struct PendingSVNPublish: Sendable {
    /// 共用 Git 目录里的引用，为同一仓库的工作树提供原子发布登记。
    static let ref = "refs/spooky/svn-publish"

    /// 引用指向的计划对象。
    let object: String

    /// 写入 SVN 前保存的范围。
    let plan: SVNPublishPlan
}
