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

    /// 账号分桶或 JSON 载荷损坏，已保护磁盘原文件且未触碰钥匙串。
    case corruptedStorage

    /// 目录锁或持久化文件写入失败（已写入的凭据已完成回滚）。
    case storageWriteFailed
}
