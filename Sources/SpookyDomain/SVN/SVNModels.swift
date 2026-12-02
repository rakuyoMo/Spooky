import Foundation

// MARK: - SVNCloneLayout

/// 克隆时导入的 SVN 路径布局。
public enum SVNCloneLayout: Sendable, Hashable {
    /// SVN URL 已指向要导入的单一路径。
    case single

    /// URL 下使用 trunk、branches 和 tags。
    case standard

    /// URL 下使用指定路径，分支或标签留空时不导入相应目录。
    case custom(trunk: String, branches: String, tags: String)
}

// MARK: - SVNRemote

/// 仓库配置中的 SVN 远端及其引用映射。
public struct SVNRemote: Sendable, Equatable, Identifiable {
    /// SVN 目录到 Git 引用的映射，分支和标签可有通配符。
    public struct Mapping: Codable, Sendable, Equatable {
        /// SVN URL 下的相对路径或模式。
        public let path: String

        /// 完整 Git 引用或模式。
        public let reference: String

        /// 由 git-svn 的本地配置构造一条映射。
        package init(path: String, reference: String) {
            self.path = path
            self.reference = reference
        }

        /// 判断 git-svn 给出的完整跟踪引用是否归这条映射。
        package func contains(_ ref: String) -> Bool {
            guard let wildcard = reference.firstIndex(of: "*") else { return reference == ref }

            let prefix = reference[..<wildcard]
            let suffix = reference[reference.index(after: wildcard)...]
            return ref.count > prefix.count + suffix.count && ref.hasPrefix(prefix) && ref.hasSuffix(suffix)
        }
    }

    /// `svn-remote` 小节名称，与 Git 远端名称属于不同配置。
    public let id: String

    /// 用于展示的 SVN 根 URL，已经去除认证信息。
    public let url: String

    /// 主线、分支与标签的路径映射。
    public let mappings: [Mapping]

    /// 已由 git-svn 建立修订映射的本地引用，供侧边栏区分同名的 Git 引用。
    public let trackedReferences: Set<String>

    /// 由仓库配置构造远端。
    package init(id: String, url: String, mappings: [Mapping], trackedReferences: Set<String> = []) {
        self.id = id
        self.url = url
        self.mappings = mappings
        self.trackedReferences = trackedReferences
    }
}

// MARK: - SVNOperation

/// SVN 操作在 Activity 和工作区进度中的名称。
public enum SVNOperation: String, CaseIterable, Codable, Hashable, Sendable {
    /// 更新跟踪引用。
    case fetch

    /// 从 SVN 更新当前分支。
    case update

    /// 把本地提交发布到 SVN。
    case publish

    /// 核对一次未结束的发布。
    case verify
}

// MARK: - SVNFailure

/// SVN 失败的可本地化原因。原始输出可能含认证信息，由执行层丢弃。
public enum SVNFailure: String, CaseIterable, Error, CoreFailureConvertible, Sendable {
    /// 所选 Git 没有 git-svn 或其运行依赖。
    case unavailable

    /// 缓存认证不可用、被拒绝，或账户没有访问权限。
    case authentication

    /// SVN 服务器证书未通过校验。
    case certificate

    /// URL、分支或跟踪引用无法确定，或确认后发生变化。
    case target

    /// 克隆目标目录已经有内容。
    case destination

    /// 工作区有改动或正在进行其它 Git 操作。
    case dirty

    /// 待发布提交含合并或空提交，无法逐笔核对。
    case history

    /// 当前分支没有待发布的提交。
    case empty

    /// SVN 跟踪引用已有更新，需要先更新当前分支。
    case behind

    /// 上一次发布仍须核对。
    case pending

    /// Git 或 SVN 命令失败。
    case command

    /// 只向界面提供结构化原因，保持认证原文留在子进程边界内。
    public func coreFailureClassification(remote _: Bool, writing _: Bool) -> CoreFailureClassification {
        CoreFailureClassification(kind: self == .unavailable ? .environment : .repository, reason: .svn(self))
    }
}
