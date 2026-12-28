import Foundation

// MARK: - PersistenceDisposition

/// 集合类业务写操作最终的持久化处置结果。
public enum PersistenceDisposition: Equatable, Hashable, Sendable {
    /// 变更已成功落盘（或写入内存持久化端口）。
    case persisted

    /// 因目录锁或磁盘暂时不可用，变更已按结构化操作入队等待后续重放。
    case queuedPending

    /// 目标状态无需改动。
    case unchanged
}

// MARK: - StorageCollectionError

/// 通用集合类持久化存储（如自定义工具栏按钮、PR 远端手动关联）的写入失败原因。
public enum StorageCollectionError: Error, Equatable, Hashable, Sendable {
    /// 磁盘分桶或业务 JSON 载荷损坏 / 类型不兼容，已保护原文件且未修改内存状态。
    case corruptedData

    /// 重放或提交时检测到不可自动合并的并发冲突。
    case conflict

    /// 持久化写入或序列化失败。
    case writeFailed
}

// MARK: - PullRequestAssociationError

/// 远端 PR / MR 手动关联写入失败原因，区分数据损坏、表单基准过期、离线重放冲突与账号失效。
public enum PullRequestAssociationError: Error, Equatable, Hashable, Sendable {
    /// 磁盘分桶或业务 JSON 载荷损坏 / 类型不兼容，已保护原文件。
    case corruptedData

    /// 提交携带的表单观察基准已过期（磁盘上该远端已被其他实例改写）。
    case staleBaseline

    /// 该远端的离线待重放操作与磁盘最新状态冲突或目标账号已失效。
    case replayConflict

    /// 目标关联指向的托管账号不存在或已被移除。
    case invalidAccount

    /// 持久化写入或序列化失败。
    case writeFailed
}

// MARK: - BookmarkMutationError

/// 仓库书签变更操作的失败原因。
public enum BookmarkMutationError: Error, Equatable, Hashable, Sendable {
    /// 书签分桶或 JSON 载荷损坏，已保护原文件且未修改内存状态。
    case corruptedData

    /// 目标文件夹不存在、不是文件夹、形成环或超出最大嵌套深度。
    case invalidTarget

    /// 检测到不可自动合并的并发冲突。
    case conflict

    /// 持久化写入或序列化失败。
    case writeFailed
}

// MARK: - BookmarkDeleteTarget

/// 用户确认删除时捕获的书签删除目标快照及其所在父文件夹标识。
public struct BookmarkDeleteTarget: Equatable, Sendable {
    /// 用户确认删除时的书签子树快照。
    public let bookmark: Bookmark

    /// 用户确认删除时该书签所在的父文件夹标识；位于最外层时为 `nil`。
    public let parentID: Bookmark.ID?

    /// 构造书签删除目标快照。
    ///
    /// - Parameters:
    ///   - bookmark: 书签子树快照。
    ///   - parentID: 所在父文件夹标识；位于最外层时为 `nil`。
    public init(bookmark: Bookmark, parentID: Bookmark.ID?) {
        self.bookmark = bookmark
        self.parentID = parentID
    }
}

// MARK: - BookmarkWriteOutcome

/// 书签新增操作成功返回的结果，包含目标书签标识与持久化处置状态。
public struct BookmarkWriteOutcome: Equatable, Hashable, Sendable {
    /// 新建或复用已有书签的稳定标识。
    public let id: Bookmark.ID

    /// 本次变更的持久化处置结果。
    public let disposition: PersistenceDisposition

    /// 构造书签新增结果。
    ///
    /// - Parameters:
    ///   - id: 书签标识。
    ///   - disposition: 持久化处置状态。
    public init(id: Bookmark.ID, disposition: PersistenceDisposition) {
        self.id = id
        self.disposition = disposition
    }
}

// MARK: - UserProfileSaveError

/// 用户身份档案保存或删除操作的失败原因。
public enum UserProfileSaveError: Error, Equatable, Hashable, Sendable {
    /// 标题与另一个已有档案重复。
    case duplicateTitle

    /// 姓名与邮箱同时与另一个已有档案重复。
    case duplicateIdentity

    /// 档案分桶或 JSON 载荷损坏，已保护原文件且未修改内存状态。
    case corruptedData

    /// 检测到不可自动合并的并发冲突。
    case conflict

    /// 持久化写入或序列化失败。
    case writeFailed
}

// MARK: - ProfileWriteOutcome

/// 用户身份档案保存成功返回的结果，包含规范化后的档案与持久化处置状态。
public struct ProfileWriteOutcome: Equatable, Sendable {
    /// 保存后的档案（标题已裁剪首尾空白）。
    public let profile: UserProfile

    /// 本次变更的持久化处置结果。
    public let disposition: PersistenceDisposition

    /// 构造身份档案保存结果。
    ///
    /// - Parameters:
    ///   - profile: 保存后的档案。
    ///   - disposition: 持久化处置状态。
    public init(profile: UserProfile, disposition: PersistenceDisposition) {
        self.profile = profile
        self.disposition = disposition
    }
}

// MARK: - HostingAccountStoreError

/// 托管账号持久化与凭据存储操作的失败原因。
public enum HostingAccountStoreError: Error, Equatable, Hashable, Sendable {
    /// 读取或写入安全凭据存储失败。
    case secretStore(KeychainError)

    /// 元数据落盘失败后，回滚已写入的安全凭据本身也失败。
    case secretRollbackFailed(KeychainError)

    /// 账号元数据已从应用移除，但清理钥匙串中的旧令牌失败（已持久化待重试记录）。
    case credentialCleanupFailed(KeychainError)

    /// 目标账号已被并发删除或重新登录轮换凭据，本次基于旧快照的删除已被拒绝。
    case conflict

    /// 账号分桶或 JSON 载荷损坏，已保护磁盘原文件且未触碰钥匙串。
    case corruptedStorage

    /// 目录锁或持久化文件写入失败（已写入的凭据已完成回滚）。
    case storageWriteFailed
}

// MARK: - HostAliasMigrationOutcome

/// SSH 主机别名跨存储迁移的结构化执行结果。
public enum HostAliasMigrationOutcome: Equatable, Hashable, Sendable {
    /// 全部关联书签、字典、凭据与进度锚点均已确认落盘。
    case persisted

    /// 尚未改动任何磁盘或凭据介质，变更已入队等待重试或取消。
    case queuedPending

    /// 无可迁移的关联记录。
    case unchanged

    /// 重读核对发现原 SSH 配置、书签身份基准或目标占用状态已变化，拒绝继续迁移。
    case conflict

    /// 已有部分介质落盘，剩余步骤失败并保留持久化进度锚点待显式重试或取消。
    case partiallyCompleted

    /// 指定的持久化迁移记录已不存在（已完成或已被取消）。
    case notFound
}

// MARK: - HostAliasCancelOutcome

/// 取消持久化主机别名迁移的结构化结果分类。
public enum HostAliasCancelOutcome: Equatable, Hashable, Sendable {
    /// 需要回滚的目标凭据副本已确认移除（或安全保留），持久化迁移记录已删除。
    case cancelled

    /// 指定的迁移记录已不存在（已完成或已取消）。
    case notFound

    /// 目标凭据副本读取 / 删除失败或进度更新失败；记录已保留在取消中状态等待再次取消。
    case cleanupIncomplete
}

// MARK: - HostAliasRenameResult

/// 发起带侧边栏冻结键的主机别名迁移返回结果。
public struct HostAliasRenameResult: Equatable, Hashable, Sendable {
    /// 已创建的持久化迁移锚点标识；无需迁移或入队前失败时为 `nil`。
    public let migrationID: String?

    /// 本次执行的结构化迁移结果。
    public let outcome: HostAliasMigrationOutcome

    /// 构造主机别名迁移返回结果。
    ///
    /// - Parameters:
    ///   - migrationID: 迁移锚点稳定标识。
    ///   - outcome: 结构化迁移结果。
    public init(migrationID: String?, outcome: HostAliasMigrationOutcome) {
        self.migrationID = migrationID
        self.outcome = outcome
    }
}

// MARK: - PendingSidebarMigrationPlan

/// 待由宿主 UI 层执行的侧边栏展开态迁移计划（仅在关联记录仍有效且前置步骤全完成时返回）。
public struct PendingSidebarMigrationPlan: Equatable, Hashable, Sendable {
    /// 关联的迁移锚点稳定标识。
    public let migrationID: String

    /// 原主机别名。
    public let oldAlias: String

    /// 目标主机别名。
    public let newAlias: String

    /// 发起迁移时冻结的侧边栏源键列表。
    public let sourceKeys: [String]

    /// 构造待执行的侧边栏展开态迁移计划。
    ///
    /// - Parameters:
    ///   - migrationID: 迁移锚点稳定标识。
    ///   - oldAlias: 原主机别名。
    ///   - newAlias: 目标主机别名。
    ///   - sourceKeys: 发起迁移时冻结的侧边栏源键列表。
    public init(
        migrationID: String,
        oldAlias: String,
        newAlias: String,
        sourceKeys: [String]
    ) {
        self.migrationID = migrationID
        self.oldAlias = oldAlias
        self.newAlias = newAlias
        self.sourceKeys = sourceKeys
    }
}

// MARK: - SidebarMigrationClaim

/// 领取待由宿主 UI 层执行的侧边栏展开态迁移计划时的结构化结果分类。
public enum SidebarMigrationClaim: Equatable, Hashable, Sendable {
    /// 锚点仍有效、前置步骤已完成且已登记开始侧边栏收尾，返回冻结迁移计划。
    case ready(PendingSidebarMigrationPlan)

    /// 当前迁移已完成或不存在待迁移的侧边栏源键。
    case notNeeded

    /// 锚点已被并发取消或进入冲突 / 授权撤销态。
    case conflict

    /// 进度锁阻塞或读写锚点失败；`partiallyCompleted` 标明是否已有任意介质发生物理变更。
    case transientFailure(partiallyCompleted: Bool)
}

// MARK: - HostAliasMigrationBeginResult

/// 在改写 `~/.ssh/config` 之前预置主机别名迁移进度锚点的结果。
public enum HostAliasMigrationBeginResult: Equatable, Hashable, Sendable {
    /// 进度锚点已成功落盘，携带稳定迁移标识。
    case started(String)

    /// 无法预置锚点或无需迁移，携带早期结果分类。
    case earlyOutcome(HostAliasMigrationOutcome)
}

// MARK: - PendingHostAliasMigrationSummary

/// 待恢复的主机别名迁移摘要（绝不含凭据原文），供设置界面展示状态并提供重试与取消操作。
public struct PendingHostAliasMigrationSummary: Equatable, Hashable, Identifiable, Sendable {
    /// 持久化进度锚点稳定标识。
    public let id: String

    /// 原主机别名。
    public let oldAlias: String

    /// 目标主机别名。
    public let newAlias: String

    /// 是否已有部分介质发生物理落盘。
    public let partiallyCompleted: Bool

    /// 上次核对或重试是否检测到基准冲突。
    public let hasConflict: Bool

    /// 仓库书签迁移步骤是否已实际落盘。
    public let bookmarksCompleted: Bool

    /// 六类持久化字典迁移步骤中是否已有字典实际落盘。
    public let dictionariesCompleted: Bool

    /// 安全凭据迁移步骤是否已产生写入或完成收敛。
    public let credentialsCompleted: Bool

    /// 记录是否处于取消清理中状态（上次取消未能清完目标凭据副本，待再次取消收敛）。
    public let isCancelling: Bool

    /// 记录是否尚有待宿主 UI 层收尾的侧边栏展开态迁移步骤。
    public let sidebarPending: Bool

    /// 构造待恢复主机别名迁移摘要。
    ///
    /// - Parameters:
    ///   - id: 迁移锚点稳定标识。
    ///   - oldAlias: 原主机别名。
    ///   - newAlias: 目标主机别名。
    ///   - partiallyCompleted: 是否已有部分介质落盘。
    ///   - hasConflict: 是否检测到基准冲突。
    ///   - bookmarksCompleted: 仓库书签是否已落盘迁移。
    ///   - dictionariesCompleted: 持久化字典是否已有落盘迁移。
    ///   - credentialsCompleted: 安全凭据是否已产生写入或收敛。
    ///   - isCancelling: 是否处于取消清理中状态。
    ///   - sidebarPending: 是否尚有待收尾的侧边栏展开态迁移步骤。
    public init(
        id: String,
        oldAlias: String,
        newAlias: String,
        partiallyCompleted: Bool,
        hasConflict: Bool,
        bookmarksCompleted: Bool = false,
        dictionariesCompleted: Bool = false,
        credentialsCompleted: Bool = false,
        isCancelling: Bool = false,
        sidebarPending: Bool = false
    ) {
        self.id = id
        self.oldAlias = oldAlias
        self.newAlias = newAlias
        self.partiallyCompleted = partiallyCompleted
        self.hasConflict = hasConflict
        self.bookmarksCompleted = bookmarksCompleted
        self.dictionariesCompleted = dictionariesCompleted
        self.credentialsCompleted = credentialsCompleted
        self.isCancelling = isCancelling
        self.sidebarPending = sidebarPending
    }
}

// MARK: - HostAliasSSHConfigBaseline

/// 发起主机别名改名时捕获的 `~/.ssh/config` 观察基准（不含私钥或口令内容）。
public struct HostAliasSSHConfigBaseline: Equatable, Hashable, Sendable {
    /// `~/.ssh/config` 文件绝对路径。
    public let configPath: String

    /// 改名后的 `HostName`。
    public let hostName: String

    /// 改名后的 `User`。
    public let user: String

    /// 改名后的 `Port`。
    public let port: String

    /// 改名后的 `IdentityFile` 路径。
    public let identityFile: String

    /// 构造 `~/.ssh/config` 主机别名观察基准。
    ///
    /// - Parameters:
    ///   - configPath: `~/.ssh/config` 文件绝对路径。
    ///   - hostName: 改名后的服务器地址。
    ///   - user: 改名后的用户名。
    ///   - port: 改名后的端口。
    ///   - identityFile: 改名后的私钥路径。
    public init(
        configPath: String,
        hostName: String,
        user: String,
        port: String,
        identityFile: String
    ) {
        self.configPath = configPath
        self.hostName = hostName
        self.user = user
        self.port = port
        self.identityFile = identityFile
    }
}
