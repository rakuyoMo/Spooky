import Foundation

// MARK: - NestedRepository

/// 工作区内发现的一个嵌套 Git 仓库。
public struct NestedRepository: Sendable, Hashable, Identifiable {
    /// 以相对路径作为稳定标识。
    public var id: String { relativePath }

    /// 相对于当前仓库工作区根目录的 POSIX 风格路径（以 `/` 分隔，无前导与尾部 `/`）。
    public let relativePath: String

    /// 嵌套仓库在仓库所在机器上的绝对路径。
    public let path: String

    /// 当前检出的完整对象 ID；未出生分支或不可读时为 nil。
    public let head: String?

    /// 当前检出的分支的完整引用名；分离 HEAD 或不可读时为 nil。
    public let branch: String?

    /// 侧边栏与详情里显示的名称：使用相对路径。
    public var name: String { relativePath }

    /// 检出分支的简短名称；分离 HEAD 或不可读时为 nil。
    public var branchName: String? {
        branch.map { $0.hasPrefix("refs/heads/") ? String($0.dropFirst("refs/heads/".count)) : $0 }
    }

    /// 创建嵌套仓库值模型；读取清单与测试使用。
    public init(
        relativePath: String,
        path: String,
        head: String? = nil,
        branch: String? = nil
    ) {
        self.relativePath = relativePath
        self.path = path
        self.head = head
        self.branch = branch
    }
}
