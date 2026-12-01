import Foundation

// MARK: - SyncStep

/// 同步的三个步骤，按 Fetch → Pull → Push 的顺序执行。
public enum SyncStep: Int, Sendable, CaseIterable, Comparable, Codable, Hashable {
    /// 获取所选远端。
    case fetch

    /// 把所选远端分支并入当前分支。
    case pull

    /// 把当前分支推回同一个远端分支。
    case push

    /// 按执行顺序比较。
    public static func < (lhs: Self, rhs: Self) -> Bool {
        lhs.rawValue < rhs.rawValue
    }
}

// MARK: - MergeOptions

/// 合并对话框的显式选项，不依赖用户的 merge.ff 等全局默认。
public struct MergeOptions: Sendable, Equatable {
    /// 把改动放入暂存区，随后由提交区创建压缩提交。
    public var squash = false

    /// 即使能够快进也创建合并提交。
    public var alwaysCreateCommit = false

    /// 非快进合并完成后立即提交。
    public var commit = true

    /// 要求目标提交有可信签名。
    public var verifySignatures = false

    /// 用户明确要求跳过相关钩子。
    public var skipHooks = false

    /// 默认允许快进，普通合并自动提交。
    public init() { }
}

// MARK: - SubmodulePushMode

/// 推送时对子模块的处理，对应 `push --recurse-submodules` 的两种取值。
public enum SubmodulePushMode: String, Sendable, CaseIterable, Codable, Hashable {
    /// 先推送子模块里远端还没有的提交。
    case onDemand = "on-demand"

    /// 推送前确认子模块引用的提交都已在远端，否则拒绝推送。
    case check
}

// MARK: - PushOptions

/// 推送对话框的附带选项；默认不推标签、不处理子模块、照常运行钩子。
public struct PushOptions: Sendable, Equatable {
    /// 在本次 refspec 之外推送全部标签。
    public var allTags = false

    /// 递归处理子模块的方式；nil 表示不处理子模块。
    public var submodules: SubmodulePushMode? = nil

    /// 用户明确要求跳过 pre-push 钩子。
    public var skipHooks = false

    /// 默认的推送选项。
    public init() { }
}
