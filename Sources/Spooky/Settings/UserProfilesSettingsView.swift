import AppKit
import SpookyKit
import SwiftUI

// MARK: - UserProfile

/// 一组可以套用到仓库的提交人身份，保存在本机偏好里，本机与服务器仓库共用。
struct UserProfile: Codable, Identifiable, Equatable {
    /// 档案的稳定标识。
    var id = UUID()

    /// 列表与菜单中显示的档案标题。
    var title: String

    /// 写入 `user.name` 的姓名。
    var name: String

    /// 写入 `user.email` 的邮箱。
    var email: String

    /// 写入 `user.signingkey` 的签名密钥；为 nil 时套用档案不改动签名配置。
    var signingKey: String?
}

// MARK: - UserProfiles

/// 身份档案的存取；设置页与提交区的身份菜单读写同一偏好键。
enum UserProfiles {
    /// 档案与其它档案的重复，有重复时不能保存。
    enum Duplicate {
        /// 标题与另一个档案相同。
        case title

        /// 姓名与邮箱都与另一个档案相同。
        case identity

        /// 显示在对话框错误区的原因。
        var message: String {
            AppLocalization.text(self == .title ? "profiles.titleExists" : "profiles.identityExists")
        }
    }

    /// 偏好键，值为档案数组的 JSON。
    static let key = "userProfiles"

    /// 解码偏好中的档案；内容损坏时视为没有档案。
    static func decode(_ data: Data) -> [UserProfile] {
        (try? JSONDecoder().decode([UserProfile].self, from: data)) ?? []
    }

    /// 编码后写回偏好。
    static func encode(_ profiles: [UserProfile]) -> Data {
        (try? JSONEncoder().encode(profiles)) ?? Data()
    }

    /// 签名密钥的简短写法：字面 SSH 公钥换成指纹，OpenPGP 指纹取末 16 位，其它写法原样显示。
    ///
    /// - Parameter value: `user.signingkey` 的值。
    static func keyDescription(_ value: String) -> String {
        if let fingerprint = SigningKeys.fingerprint(ofLiteral: value) {
            return fingerprint
        }

        guard value.count > 16, value.allSatisfy(\.isHexDigit) else {
            return value
        }

        return value.suffix(16).uppercased()
    }

    /// 签名密钥菜单里一把密钥的名称，各处的签名密钥菜单共用。
    ///
    /// GPG 写 `GPG: <签名人> (<指纹末 8 位>)`；SSH 有注释时写 `SSH: <注释> (<指纹末 8 位>)`，注释是现有文件的路径时把家目录缩写成 `~`；
    /// 注释去掉首尾空白后为空时写 `SSH: (<指纹末 8 位>)`。SSH 的指纹末 8 位取 `SHA256:` 指纹字符串的最后 8 个字符。
    ///
    /// - Parameters:
    ///   - key: 本机的一把签名密钥。
    ///   - home: 用户主目录。
    static func title(of key: SigningKey, home: String = NSHomeDirectory()) -> String {
        let fingerprint = "(" + key.fingerprint.suffix(8) + ")"

        guard key.format == .ssh else {
            return "GPG: " + (key.signer.map { $0 + " " } ?? "") + fingerprint
        }

        let comment = key.comment?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""

        guard !comment.isEmpty else {
            return "SSH: " + fingerprint
        }

        // ssh-add 加入的密钥以私钥路径作注释，路径存在时缩写家目录
        let name = FileManager.default.fileExists(atPath: comment)
            ? HomePath.abbreviated(comment, home: home)
            : comment

        return "SSH: " + name + " " + fingerprint
    }

    /// 签名密钥菜单里本机找不到的已配置密钥：显示配置的值，超过 60 个字符时只留前 28 个与后 31 个，中间写 `...`。
    ///
    /// - Parameter value: `user.signingkey` 的值。
    static func unknownKeyTitle(_ value: String) -> String {
        guard value.count > 60 else { return value }

        return "\(value.prefix(28))...\(value.suffix(31))"
    }

    /// 身份菜单里签名密钥的简述：`GPG: <指纹末 8 位>` 或 `SSH: <指纹末 8 位>`，末 8 位的取法与 `title(of:)` 相同。
    ///
    /// - Parameter key: 本机的一把签名密钥。
    static func shortTitle(of key: SigningKey) -> String {
        (key.format == .ssh ? "SSH: " : "GPG: ") + key.fingerprint.suffix(8)
    }

    /// 档案与其它档案的重复：先看标题，再看姓名与邮箱是否同时相同；没有重复时为 nil。
    ///
    /// 标题去掉首尾空格后比较，与保存时的写法一致；姓名与邮箱按原字符串比较，签名密钥不参与。
    ///
    /// - Parameters:
    ///   - profile: 要保存的档案。
    ///   - profiles: 已有的全部档案；与 `profile` 标识相同的是它自己，编辑时不和自己比较。
    static func duplicate(of profile: UserProfile, in profiles: [UserProfile]) -> Duplicate? {
        let others = profiles.filter { $0.id != profile.id }
        let title = profile.title.trimmingCharacters(in: .whitespaces)

        if others.contains(where: { $0.title == title }) {
            return .title
        }

        if others.contains(where: { $0.name == profile.name && $0.email == profile.email }) {
            return .identity
        }

        return nil
    }
}

// MARK: - UserProfilesSettingsView

/// User Profiles 设置页：左侧档案列表与增删按钮，右侧所选档案的详情与编辑入口。
struct UserProfilesSettingsView: View {
    /// 签名密钥从本应用选择的 SSH agent 读取。
    let transport: TransportRuntime

    /// 全部档案的 JSON。
    @AppStorage(UserProfiles.key)
    private var storage = Data()

    /// 列表中选中的档案。
    @State
    private var selection: UserProfile.ID?

    /// 本机可用的签名密钥，供详情显示签名人与编辑时选择。
    @State
    private var keys: [SigningKey] = []

    /// 等待确认删除的档案。
    @State
    private var deleting: UserProfile?

    /// 250 pt 列表、8 pt 间距与带边框的详情，底部是说明文字。
    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(alignment: .top, spacing: 8) {
                profileList
                    .frame(width: 250)

                detail
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                    .overlay(RoundedRectangle(cornerRadius: 5).stroke(AppPalette.color("general_border_color")))
            }

            Text(AppLocalization.text("profiles.help"))
                .foregroundStyle(.secondary)
        }
        .padding(20)
        .frame(width: 900, height: 381)
        .alert(
            AppLocalization.text("profiles.delete.title"),
            isPresented: Binding(get: { deleting != nil }, set: { if !$0 { deleting = nil } }),
            presenting: deleting
        ) { profile in
            Button(AppLocalization.text("profiles.delete.submit"), role: .destructive) { delete(profile) }
            Button(AppLocalization.text("action.cancel"), role: .cancel) { deleting = nil }
        } message: { profile in
            Text(AppLocalization.text("profiles.delete.message", profile.title))
        }
        .task {
            keys = await SigningKeys.local(settings: transport.localSettings)
        }
    }
}

// MARK: - Private

extension UserProfilesSettingsView {
    /// 解码后的档案。
    private var profiles: [UserProfile] { UserProfiles.decode(storage) }

    /// 单列、无表头的表格与贴在底部的 + / − 操作条。
    private var profileList: some View {
        VStack(spacing: 0) {
            Table(profiles, selection: $selection) {
                TableColumn(AppLocalization.text("settings.profiles")) { profile in
                    VStack(alignment: .leading, spacing: 2) {
                        Text(profile.title)
                        Text(profile.name + " <" + profile.email + ">")
                            .font(.system(size: 11))
                            .foregroundStyle(.secondary)
                    }
                    .lineLimit(1)
                }
            }
            .tableColumnHeaders(.hidden)
            .alternatingRowBackgrounds(.disabled)
            .accessibilityIdentifier("user-profiles")

            Divider()
            listActions
        }
        .overlay(Rectangle().stroke(AppPalette.color("general_border_color")))
    }

    /// 列表底部 20 pt 的 + / − 操作条；没有选中档案时 − 不可用。
    private var listActions: some View {
        HStack(spacing: 0) {
            Button {
                edit(UserProfile(title: AppLocalization.text("profiles.newProfile"), name: "", email: ""))
            } label: {
                Image(systemName: "plus").frame(width: 24, height: 20)
            }
            .accessibilityLabel(AppLocalization.text("profiles.add"))

            Button {
                deleting = profiles.first { $0.id == selection }
            } label: {
                Image(systemName: "minus").frame(width: 24, height: 20)
            }
            .disabled(selection == nil)
            .accessibilityLabel(AppLocalization.text("profiles.remove"))

            Spacer(minLength: 0)
        }
        .buttonStyle(.borderless)
    }

    /// 所选档案：首字母头像、粗体标题、分隔线下的身份、签名密钥与签名人，右下角为编辑按钮；没有选中时是不带图标的空状态。
    private var detail: some View {
        ZStack(alignment: .topLeading) {
            Color.clear

            if let profile = profiles.first(where: { $0.id == selection }) {
                profileDetail(profile)
            } else {
                EmptyStateView(title: AppLocalization.text("profiles.noSelection"), message: "", symbol: nil)
            }
        }
    }

    /// 一个档案的详情。
    private func profileDetail(_ profile: UserProfile) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 12) {
                InitialsAvatar(name: profile.name, size: 50)
                Text(profile.title)
                    .font(.system(size: 16, weight: .bold))
                    .lineLimit(1)
                    .help(profile.title)
            }

            Divider()

            Grid(alignment: .leadingFirstTextBaseline, horizontalSpacing: 8, verticalSpacing: 8) {
                detailRow("profiles.userName", value: profile.name)
                detailRow("profiles.email", value: profile.email)

                if let key = profile.signingKey {
                    detailRow("profiles.signingKey", value: UserProfiles.keyDescription(key))
                }

                // 签名人是本机钥匙环里这把 OpenPGP 密钥的用户标识；SSH 密钥与本机找不到的密钥没有这一行。
                if
                    let key = profile.signingKey,
                    let signer = keys.first(where: { $0.format == .openpgp && $0.matches(key) })?.signer
                {
                    detailRow("profiles.signer", value: signer)
                }
            }

            Spacer(minLength: 0)

            HStack {
                Spacer(minLength: 0)
                Button(AppLocalization.text("profiles.edit")) { edit(profile) }
            }
        }
        .padding(20)
    }

    /// 次级文字色的标签与可选中的值。
    private func detailRow(_ label: String, value: String) -> some View {
        GridRow {
            Text(AppLocalization.text(label))
                .foregroundStyle(.secondary)
                .gridColumnAlignment(.trailing)
            Text(value)
                .textSelection(.enabled)
                .lineLimit(1)
                .truncationMode(.middle)
                .help(value)
        }
    }

    /// 已有档案原位替换，新档案追加到末尾并选中。
    /// 确认后删除档案；删除只改档案列表，不动任何 Git 配置。
    private func delete(_ profile: UserProfile) {
        storage = UserProfiles.encode(profiles.filter { $0.id != profile.id })
        deleting = nil

        if selection == profile.id {
            selection = nil
        }
    }

    /// 在设置窗口上打开编辑框；关闭后重新列出密钥，agent 里的密钥可能在编辑期间增减。
    private func edit(_ profile: UserProfile) {
        UserProfileEditor.present(
            profile,
            profiles: profiles,
            keys: keys,
            transport: transport,
            in: NSApp.keyWindow,
            callbacks: (save, { Task { keys = await SigningKeys.local(settings: transport.localSettings) } })
        )
    }

    /// 新建的档案追加到列表末尾，已有的档案原位更新，并选中它。
    private func save(_ profile: UserProfile) {
        var current = profiles

        if let index = current.firstIndex(where: { $0.id == profile.id }) {
            current[index] = profile
        } else {
            current.append(profile)
        }

        storage = UserProfiles.encode(current)
        selection = profile.id
    }
}

// MARK: - UserProfileEditor

/// 新建或更新档案的对话框：标题、姓名、邮箱与签名密钥；签名密钥从本机的密钥里选，或不带密钥。
///
/// 标题、姓名与邮箱都不能为空；标题不能与其它档案重名，姓名与邮箱不能同时与其它档案相同。
struct UserProfileEditor: View {
    /// 刷新密钥时读取本应用当前的 SSH agent。
    let transport: TransportRuntime

    /// 编辑中的副本。
    @State
    private var profile: UserProfile

    /// 新建档案；否则是更新已有的档案。
    let isNew: Bool

    /// 已有的全部档案，用来检查重复。
    let profiles: [UserProfile]

    /// 保存回调。
    let onSave: (UserProfile) -> Void

    /// 关闭对话框。
    let close: () -> Void

    /// 本机可用的签名密钥；先用打开时传入的，打开后重新列出，agent 里的密钥可能随时增减。
    @State
    private var keys: [SigningKey]

    /// 打开时档案里的签名密钥；本机找不到它时仍作为一项留在菜单里。
    private let configuredKey: String?

    /// 对话框骨架里放标签右对齐的四行表单。
    var body: some View {
        DialogLayout(
            title: AppLocalization.text(isNew ? "profiles.create.title" : "profiles.update.title"),
            message: AppLocalization.text(isNew ? "profiles.create.message" : "profiles.update.message"),
            submitTitle: AppLocalization.text(isNew ? "profiles.create.submit" : "profiles.update.submit"),
            error: duplicate?.message,
            canSubmit: duplicate == nil
                && ![profile.title, profile.name, profile.email]
                .contains { $0.trimmingCharacters(in: .whitespaces).isEmpty },
            cancel: close,
            submit: {
                var saved = profile
                saved.title = profile.title.trimmingCharacters(in: .whitespaces)
                saved.signingKey = selectedKey.wrappedValue
                onSave(saved)
                close()
            }
        ) {
            Grid(alignment: .leadingFirstTextBaseline, horizontalSpacing: 8, verticalSpacing: 8) {
                field("profiles.title", text: $profile.title)
                field("profiles.userName", text: $profile.name)
                field("profiles.email", text: $profile.email)
                signingKeyRow
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 20)
        }
        .task {
            keys = await SigningKeys.local(settings: transport.localSettings)
        }
    }

    /// 以档案的副本创建编辑框。
    ///
    /// - Parameters:
    ///   - profile: 要编辑的档案。
    ///   - isNew: 是否新建档案。
    ///   - profiles: 已有的全部档案。
    ///   - keys: 已列出的签名密钥。
    ///   - onSave: 保存回调。
    ///   - close: 关闭对话框。
    init(
        profile: UserProfile,
        isNew: Bool,
        profiles: [UserProfile],
        keys: [SigningKey],
        transport: TransportRuntime,
        onSave: @escaping (UserProfile) -> Void,
        close: @escaping () -> Void
    ) {
        self.transport = transport
        _profile = State(initialValue: profile)
        _keys = State(initialValue: keys)
        self.isNew = isNew
        self.profiles = profiles
        self.onSave = onSave
        self.close = close
        configuredKey = profile.signingKey
    }
}

// MARK: - UserProfileEditor Presenting

extension UserProfileEditor {
    /// 以 sheet 编辑档案；保存交回设置页，关窗时由设置页重新读取签名密钥。
    static func present(
        _ profile: UserProfile,
        profiles: [UserProfile],
        keys: [SigningKey],
        transport: TransportRuntime,
        in window: NSWindow?,
        callbacks: (save: (UserProfile) -> Void, closed: () -> Void)
    ) {
        guard let window else {
            return
        }

        DialogWindow.present(on: window) { close in
            UserProfileEditor(
                profile: profile,
                isNew: !profiles.contains { $0.id == profile.id },
                profiles: profiles,
                keys: keys,
                transport: transport,
                onSave: callbacks.save
            ) {
                close()
                callbacks.closed()
            }
        }
    }
}

// MARK: - UserProfileEditor Private

extension UserProfileEditor {
    /// 编辑中的档案与其它档案的重复。
    private var duplicate: UserProfiles.Duplicate? {
        UserProfiles.duplicate(of: profile, in: profiles)
    }

    /// 本机找不到的已配置密钥，菜单里显示为不可选的一项。
    private var unknownKey: String? {
        configuredKey.flatMap { value in keys.contains { $0.matches(value) } ? nil : value }
    }

    /// 菜单的选中项：档案的密钥能对上本机的某把密钥时选中那一把，保存时写入它的完整写法。
    private var selectedKey: Binding<String?> {
        Binding(
            get: { profile.signingKey.map { value in keys.first { $0.matches(value) }?.value ?? value } },
            set: { profile.signingKey = $0 }
        )
    }

    /// 签名密钥的弹出菜单：本机的 OpenPGP 与 SSH 密钥，找不到的已配置密钥，最后是不带密钥；本机没有密钥时整行不可用。
    ///
    /// 下拉填满输入列，与上面几行的输入框左右对齐；菜单项与弹出按钮都不带提示。
    private var signingKeyRow: some View {
        GridRow {
            Text(AppLocalization.text("profiles.signingKey"))
                .foregroundStyle(keys.isEmpty ? Color(nsColor: .disabledControlTextColor) : Color.primary)
                .fixedSize()
                .gridColumnAlignment(.trailing)

            SigningKeyPopUp(keys: keys, unknown: unknownKey, selection: selectedKey, showsToolTips: false)
                .disabled(keys.isEmpty)
                .accessibilityLabel(AppLocalization.text("profiles.signingKey"))
        }
    }

    /// 一行标签与占满余下宽度、可见高 24 pt 的输入框；输入列至少从 145 开始，标签长时随之右移，头部文字跟着它。
    private func field(_ label: String, text: Binding<String>) -> some View {
        DialogFormRow(label: AppLocalization.text(label)) {
            SettingsTextField(text: text, label: AppLocalization.text(label))
                .frame(maxWidth: .infinity)
        }
    }
}
