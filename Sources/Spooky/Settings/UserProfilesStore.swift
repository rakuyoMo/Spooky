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

    /// 保存档案并返回裁剪空白后的结果。
    ///
    /// - Parameter profile: 要新增或更新的档案。
    /// - Returns: 保存后的档案。
    @discardableResult
    func save(_ profile: UserProfile) throws -> UserProfile {
        defer { items = core.profiles }

        do {
            let outcome = try core.save(profile)
            return outcome.profile
        } catch UserProfileSaveError.conflict {
            // 已同步最新磁盘列表并将冲突交由本次界面提示，消费旧离线冲突队列以便用户确认后再次保存成功。
            _ = core.reload()
            throw UserProfileSaveError.conflict
        }
    }

    /// 删除指定标识的身份档案；持久化异常时抛出 ``UserProfileSaveError``。
    ///
    /// - Parameter id: 要删除的档案标识。
    func delete(_ id: UserProfile.ID) throws {
        defer { items = core.profiles }

        do {
            try core.delete(id)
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
