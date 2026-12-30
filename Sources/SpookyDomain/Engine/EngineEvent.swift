import Foundation

// MARK: - StagingPhase

/// 仓库工作区暂存写操作的执行阶段，用于决定刷新是否撤回临时勾选覆盖。
public enum StagingPhase: Sendable, Equatable {
    /// 没有暂存写操作。
    case idle

    /// 暂存写操作已排进仓库写队列，等待轮到执行。
    case waiting

    /// 暂存写操作正在执行。
    case running
}

// MARK: - DiffHunkAddress

/// 单个补丁块在当前快照中的寻址位置，只用于定位，跨重载身份由块原文字节决定。
public struct DiffHunkAddress: Sendable, Equatable, Hashable {
    /// 文件段序号。
    public let fileID: Int

    /// 块序号。
    public let hunkID: Int

    /// 创建补丁块地址。
    public init(fileID: Int, hunkID: Int) {
        self.fileID = fileID
        self.hunkID = hunkID
    }
}

// MARK: - RepositoryEngineEvent

/// 无头仓库引擎面向表现层发布的增量事件：采用纯值负载与句柄版本标识，避免在细粒度变化时拷贝大快照。
public enum RepositoryEngineEvent: Sendable, Equatable {
    /// 仓库身份已打开或切换，版本号递增。
    case opened(location: RepositoryLocation, generation: Int)

    /// 工作区状态快照已更新（携带修订号与条目数量，按需读取完整条目）。
    case workingCopyUpdated(revision: UInt64, entryCount: Int)

    /// 乐观暂存状态或行级勾选覆盖发生增量变化。
    case stagingChanged(phase: StagingPhase, overrides: [StatusRowID: Bool])

    /// 单个补丁块的逻辑行选区计数或选区范围发生变化。
    case diffSelectionChanged(scope: DiffSelectionScope?, revision: UUID, hunk: DiffHunkAddress?, publishedCount: Int)

    /// 仓库写队列忙碌状态或执行中的操作发生变化。
    case writeQueueChanged(location: RepositoryLocation, isIdle: Bool, hasUserWrite: Bool, activeOperation: OperationDescriptor?)

    /// 仓库撤销或重做栈发生变化。
    case undoHistoryChanged(location: RepositoryLocation, canUndo: Bool, canRedo: Bool)

    /// 远端连接状态发生变化。
    case connectionStateChanged(RemoteConnectionState?)

    /// 引擎设置快照更新。
    case settingsChanged(EngineSettings)

    /// 远端后台轮询周期到期，请求执行一次轻量工作区刷新。
    case pollRefreshRequested(generation: Int, epoch: UInt64)

    /// 双版本比较状态、提交列表或变更集已更新（携带修订号与已加载提交数量）。
    case revisionComparisonUpdated(revision: UInt64, commitCount: Int)

    /// 历史列表状态、分页或引用快照已更新（携带修订号与已加载提交数量）。
    case historyUpdated(revision: UInt64, commitCount: Int)

    /// 文件历史列表、筛选或详情状态已更新（携带修订号与已加载提交数量）。
    case fileHistoryUpdated(revision: UInt64, commitCount: Int)

    /// 文件原文、Blame 或贡献者状态已更新（携带修订号）。
    case fileContentUpdated(revision: UInt64)

    /// 储藏列表或详情状态已更新（携带修订号与储藏数量）。
    case stashesUpdated(revision: UInt64, count: Int)

    /// 引用日志列表状态已更新（携带修订号与已加载条数）。
    case reflogUpdated(revision: UInt64, entryCount: Int)

    /// 子模块清单或概况状态已更新（携带修订号与子模块数量）。
    case submodulesUpdated(revision: UInt64, count: Int)

    /// 工作树清单状态已更新（携带修订号与工作树数量）。
    case worktreesUpdated(revision: UInt64, count: Int)

    /// 嵌套仓库清单状态已更新（携带修订号与嵌套仓库数量）。
    case nestedRepositoriesUpdated(revision: UInt64, count: Int)

    /// 分支审阅清单、筛选或选择状态已更新（携带修订号与条目数量）。
    case branchesReviewUpdated(revision: UInt64, itemCount: Int)

    /// Pull Request / Merge Request 列表、关联或详情状态已更新（携带修订号与条目数量）。
    case pullRequestsUpdated(revision: UInt64, itemCount: Int)

    /// Pull Request 检查汇总与作业日志状态已更新（携带修订号）。
    case pullRequestChecksUpdated(revision: UInt64)

    /// Pull Request 对话时间线、行内评审线程或编辑器状态已更新（携带修订号）。
    case pullRequestConversationUpdated(revision: UInt64)

    /// 仓库引擎句柄已显式关闭并释放资源。
    case closed(generation: Int)
}

// MARK: - CoreEngineDeltaEvent

/// 应用级无头核心引擎广播的增量事件，对应 Rust `FfiEngineEvent`。
public enum CoreEngineDeltaEvent: Sendable, Equatable {
    /// 核心运行配置快照已变更。
    case settingsChanged(EngineSettings)

    /// 仓库书签树、最近清空时间或失效标记已更新。
    case bookmarksUpdated(count: Int, missingCount: Int)

    /// 仓库列表中的指定仓库工作树读取已结束。
    case worktreesUpdated(location: RepositoryLocation)

    /// 仓库书签的工作树展开状态已切换。
    case worktreeExpansionChanged

    /// 用户提交身份档案列表已更新。
    case userProfilesChanged

    /// 文本区主题列表、无效文件清单或外观选中项已更新。
    case themesChanged

    /// 自定义工具栏按钮列表已更新。
    case toolbarButtonsChanged

    /// 托管服务账号列表已更新。
    case hostingAccountsChanged

    /// Git 凭据作用域已变更。
    case credentialScopesChanged([String])

    /// 活动记录列表已变更。
    case activitiesChanged
}

// MARK: - DiffSelectionScope

/// 补丁行选区所属的文件与比较侧，纯值可跨引擎边界传递。
public struct DiffSelectionScope: Sendable, Equatable, Hashable {
    /// 列表中的文件及条目类型。
    public let row: StatusRowID

    /// 当前比较侧。
    public let side: DiffSide

    /// 创建行选区作用域。
    public init(row: StatusRowID, side: DiffSide) {
        self.row = row
        self.side = side
    }
}
