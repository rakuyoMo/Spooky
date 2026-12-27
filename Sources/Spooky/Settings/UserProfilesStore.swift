import Foundation
import Observation
import SpookyDomain
import SpookyServices

// MARK: - UserProfilesStore

/// 提交人身份档案的 `@Observable` UI 桥接层：增删改查、判重与持久化委托给无头 ``UserProfilesEngine``。
@MainActor
@Observable
final class UserProfilesStore {
    /// 持久化键，值为档案数组的 JSON。
    static let key = UserProfile.key

    /// 底层无头身份档案引擎。
    @ObservationIgnored
    let core: UserProfilesEngine

    /// 已保存的全部身份档案列表。
    private(set) var items: [UserProfile]

    /// 档案写操作返回持久化处置结果后的同步回调，供应用引擎刷新待保存状态。
    @ObservationIgnored
    var onPersistenceDisposition: (@MainActor (PersistenceDisposition) -> Void)? = nil

    /// 从持久化端口创建或接管无头身份档案引擎。
    ///
    /// - Parameter persistence: 持久化端口，测试可注入内存实现或临时偏好域。
    convenience init(persistence: any PersistencePort) {
        self.init(core: UserProfilesEngine(persistence: persistence))
    }

    /// 绑定一个无头身份档案引擎实例。
    ///
    /// - Parameter core: 无头身份档案引擎。
    init(core: UserProfilesEngine) {
        self.core = core
        items = core.profiles

        core.onChange = { [weak self] updated in
            self?.items = updated
        }
    }

    /// 检查目标档案是否与已有档案冲突。
    ///
    /// - Parameter profile: 待保存的档案。
    /// - Returns: 冲突类别；无冲突时返回 nil。
    func duplicate(of profile: UserProfile) -> UserProfileDuplicate? {
        core.duplicate(of: profile)
    }

    /// 显式新增身份档案并返回裁剪空白后的结果。
    ///
    /// - Parameter profile: 要新增的档案。
    /// - Returns: 保存后的档案。
    @discardableResult
    func create(_ profile: UserProfile) throws -> UserProfile {
        try performSave { try core.create(profile) }
    }

    /// 显式编辑既有身份档案（携带打开编辑器时的基准快照），防止过期编辑复活已删记录或覆盖他人更新。
    ///
    /// - Parameters:
    ///   - expectedBase: 打开编辑器时捕获的原始档案快照。
    ///   - profile: 编辑后的目标档案。
    /// - Returns: 保存后的档案。
    @discardableResult
    func update(basedOn expectedBase: UserProfile, _ profile: UserProfile) throws -> UserProfile {
        try performSave { try core.update(basedOn: expectedBase, profile) }
    }

    /// 保存档案并返回裁剪空白后的结果。
    ///
    /// - Parameter profile: 要新增或更新的档案。
    /// - Returns: 保存后的档案。
    @discardableResult
    func save(_ profile: UserProfile) throws -> UserProfile {
        try performSave { try core.save(profile) }
    }

    /// 执行身份档案写操作并在冲突时重载磁盘最新列表。
    private func performSave(_ action: () throws -> ProfileWriteOutcome) throws -> UserProfile {
        defer { items = core.profiles }

        do {
            let outcome = try action()
            onPersistenceDisposition?(outcome.disposition)
            return outcome.profile
        } catch UserProfileSaveError.conflict {
            // 已同步最新磁盘列表并将冲突交由本次界面提示，消费旧离线冲突队列以便用户确认后再次操作。
            _ = core.reload()
            throw UserProfileSaveError.conflict
        }
    }

    /// 删除指定标识的身份档案；持久化异常时抛出 ``UserProfileSaveError``。
    ///
    /// - Parameter id: 要删除的档案标识。
    /// - Returns: 本次删除的持久化处置结果。
    @discardableResult
    func delete(_ id: UserProfile.ID) throws -> PersistenceDisposition {
        try performDelete { try core.delete(id) }
    }

    /// 基于确认弹窗弹出时冻结的档案快照执行删除；并发修改或已删时抛出 ``UserProfileSaveError/conflict``。
    ///
    /// - Parameter profile: 确认删除时冻结的身份档案快照。
    /// - Returns: 本次删除的持久化处置结果。
    @discardableResult
    func delete(_ profile: UserProfile) throws -> PersistenceDisposition {
        try performDelete { try core.delete(profile) }
    }

    /// 执行身份档案删除并在冲突时重载磁盘最新列表。
    private func performDelete(
        _ action: () throws -> PersistenceDisposition
    ) throws -> PersistenceDisposition {
        defer { items = core.profiles }

        do {
            let disposition = try action()
            onPersistenceDisposition?(disposition)
            return disposition
        } catch UserProfileSaveError.conflict {
            _ = core.reload()
            throw UserProfileSaveError.conflict
        }
    }

    /// 从持久化端口重新加载身份档案列表。
    @discardableResult
    func reload() -> [UserProfile] {
        items = core.reload()
        return items
    }
}
