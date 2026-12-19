import Foundation

// MARK: - BranchMetadata

/// 本地分支写在仓库配置里的附加信息：置顶、归档、父分支与分支整理的标记。
///
/// 值存放在 `branch.<名称>` 段，`git branch -m` 改名时随段移动，删除分支时随段清除。
public struct BranchMetadata: Sendable, Equatable {
    /// 是否置顶在侧边栏的 Pinned 分组。
    public var isPinned: Bool

    /// 是否归入 Archived Branches 分组。
    public var isArchived: Bool

    /// 父分支的完整引用名；与基准分支比较、Update Branch 以它为基准。
    public var parent: String?

    /// 自动归档时跳过这个分支。
    public var skipsAutoArchive = false

    /// 由自动归档归入、还没有看过；Archived Branches 分组标题据此显示圆点。
    public var needsArchiveReview = false

    /// 创建一份分支信息，默认既不置顶也不归档、没有父分支，也没有分支整理的标记。
    public init(isPinned: Bool = false, isArchived: Bool = false, parent: String? = nil) {
        self.isPinned = isPinned
        self.isArchived = isArchived
        self.parent = parent
    }

}
