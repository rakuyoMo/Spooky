import Foundation

// MARK: - UserProfile

/// 一组可以套用到仓库的提交人身份，保存在持久化端口里，本机与服务器仓库共用。
public struct UserProfile: Codable, Identifiable, Equatable, Hashable, Sendable {
    /// 持久化键，值为档案数组的 JSON。
    public static let key = "userProfiles"

    /// 档案的稳定标识。
    public var id: UUID

    /// 列表与菜单中显示的档案标题。
    public var title: String

    /// 写入 `user.name` 的姓名。
    public var name: String

    /// 写入 `user.email` 的邮箱。
    public var email: String

    /// 写入 `user.signingkey` 的签名密钥；为 nil 时套用档案不改动签名配置。
    public var signingKey: String?

    /// 构造提交人身份档案。
    ///
    /// - Parameters:
    ///   - id: 档案稳定标识，默认生成新 UUID。
    ///   - title: 列表与菜单中显示的标题。
    ///   - name: 提交作者姓名。
    ///   - email: 提交作者邮箱。
    ///   - signingKey: 可选签名密钥。
    public init(
        id: UUID = UUID(),
        title: String,
        name: String,
        email: String,
        signingKey: String? = nil
    ) {
        self.id = id
        self.title = title
        self.name = name
        self.email = email
        self.signingKey = signingKey
    }
}

// MARK: - UserProfileDuplicate

/// 用户身份档案与已有档案冲突的类别，存在重复时不能保存。
public enum UserProfileDuplicate: Error, Equatable, Hashable, Sendable {
    /// 标题与另一个档案相同。
    case title

    /// 姓名与邮箱同时与另一个档案相同。
    case identity
}
