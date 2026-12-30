import AppKit
import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - UserProfileDuplicate + Localization

extension UserProfileDuplicate {
    /// 显示在对话框错误区的本地化冲突说明。
    var message: String {
        AppLocalization.text(self == .title ? "profiles.titleExists" : "profiles.identityExists")
    }
}

// MARK: - UserProfileSaveError + Localization

extension UserProfileSaveError {
    /// 显示在对话框错误区的本地化失败说明，准确区分重复冲突与持久化存储异常。
    var localizedErrorMessage: String {
        switch self {
        case .duplicateTitle:
            UserProfileDuplicate.title.message

        case .duplicateIdentity:
            UserProfileDuplicate.identity.message

        case .corruptedData, .conflict, .writeFailed:
            AppFailure(error: self, opening: false, location: nil, writing: true).message
        }
    }
}

// MARK: - UserProfiles

/// 身份档案的键名常量与签名密钥界面文案格式化辅助工具；读写与判重统一交由 ``UserProfilesStore``。
enum UserProfiles {
    /// 持久化键，值为档案数组的 JSON。
    static let key = UserProfile.key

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
}

// MARK: - UserProfilesSettingsView

/// 身份档案区：左侧档案列表与增删按钮，右侧所选档案的详情与编辑入口。
struct UserProfilesSettingsView: View {
    /// 读取本机签名密钥的主机引擎。
    let hosts: HostEngine

    /// 应用级身份档案状态存储。
    let profiles: UserProfilesStore

    /// 列表中选中的档案。
    @State
    private var selection: UserProfile.ID?

    /// 本机可用的签名密钥，供详情显示签名人与编辑时选择。
    @State
    private var keys: [SigningKey] = []

    /// 等待确认删除的档案。
    @State
    private var deleting: UserProfile?

    /// 删除或存储操作失败时的提示错误。
    @State
    private var failure: AppFailure?

    /// 区标题、250 pt 列表与带边框的详情，底部是说明文字。
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(AppLocalization.text("settings.profiles"))
                .fontWeight(.semibold)

            HStack(alignment: .top, spacing: 8) {
                profileList
                    .frame(width: 250)

                detail
                    .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                    .overlay(RoundedRectangle(cornerRadius: 5).stroke(AppPalette.color("general_border_color")))
            }
            .frame(height: 222)

            Text(AppLocalization.text("profiles.help"))
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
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
        .alert(
            failure?.title ?? "",
            isPresented: Binding(get: { failure != nil }, set: { if !$0 { failure = nil } }),
            presenting: failure
        ) { _ in
            Button(AppLocalization.text("action.ok")) { failure = nil }
        } message: { failure in
            Text(failure.message)
        }
        .task {
            await reloadKeys()
        }
    }
}

// MARK: - Private

extension UserProfilesSettingsView {
    /// 单列、无表头的表格与贴在底部的 + / − 操作条。
    private var profileList: some View {
        VStack(spacing: 0) {
            Table(profiles.items, selection: $selection) {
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
                addNewProfile()
            } label: {
                Image(systemName: "plus").frame(width: 24, height: 20)
            }
            .accessibilityLabel(AppLocalization.text("profiles.add"))

            Button {
                deleting = profiles.items.first { $0.id == selection }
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

            if let profile = profiles.items.first(where: { $0.id == selection }) {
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

    /// 确认后按确认弹窗冻结的档案快照删除档案；删除只改档案列表，不动任何 Git 配置；存储失败时弹出提示且保留选中项。
    private func delete(_ profile: UserProfile) {
        deleting = nil

        do {
            try profiles.delete(profile)

            if selection == profile.id {
                selection = nil
            }
        } catch {
            failure = AppFailure(error: error, opening: false, location: nil, writing: true)
        }
    }

    /// 按当前本机全局生效 OpenPGP 程序刷新可用签名密钥列表，任务取消时保留既有列表。
    private func reloadKeys() async {
        let configured = await hosts.localConfiguredGPGProgram()

        guard !Task.isCancelled else {
            return
        }

        let loaded = await hosts.localSigningKeys(configuredProgram: configured)

        guard !Task.isCancelled else {
            return
        }

        keys = loaded
    }

    /// 在设置窗口上打开新增档案编辑框，显式走 `create` 路径。
    private func addNewProfile() {
        let draft = UserProfile(title: AppLocalization.text("profiles.newProfile"), name: "", email: "")

        UserProfileEditor.present(
            draft,
            originalProfile: nil,
            profiles: profiles,
            keys: keys,
            hosts: hosts,
            in: NSApp.keyWindow,
            callbacks: (
                { saved in
                    let created = try profiles.create(saved)
                    selection = created.id
                },
                { Task { await reloadKeys() } }
            )
        )
    }

    /// 在设置窗口上打开既有档案编辑框，冻结打开时的基准快照以防止过期编辑复活已删记录。
    private func edit(_ profile: UserProfile) {
        let original = profile

        UserProfileEditor.present(
            profile,
            originalProfile: original,
            profiles: profiles,
            keys: keys,
            hosts: hosts,
            in: NSApp.keyWindow,
            callbacks: (
                { saved in
                    let updated = try profiles.update(basedOn: original, saved)
                    selection = updated.id
                },
                { Task { await reloadKeys() } }
            )
        )
    }
}

// MARK: - UserProfileEditor

/// 新建或更新档案的对话框：标题、姓名、邮箱与签名密钥；签名密钥从本机的密钥里选，或不带密钥。
///
/// 标题、姓名与邮箱都不能为空；标题不能与其它档案重名，姓名与邮箱不能同时与其它档案相同。
/// 持久化保存失败时保留输入不关闭弹窗，展示真实错误文案并允许修复磁盘后直接重试。
struct UserProfileEditor: View {
    /// 档案编辑框的可观察表单状态，隔离输入保留与提交重试逻辑便于界面绑定与无窗测试。
    @MainActor
    @Observable
    final class FormState {
        /// 编辑中的档案副本。
        var profile: UserProfile

        /// 最近一次保存失败的错误说明；字段变化或重试成功后清空。
        var saveError: String? = nil

        /// 本机可用的签名密钥；先用打开时传入的，打开后异步刷新并按代次丢弃过期或已取消回写。
        private(set) var keys: [SigningKey]

        /// 本机全局配置中生效的 OpenPGP 程序路径（已展开 `~`）。
        private(set) var configuredGPGProgram: String? = nil

        /// 本机 GPG 探测状态，决定菜单底部 “新建 GPG 密钥…” 项是否可用及提示文案。
        private(set) var gpgAvailability = LocalGPGAvailability.notFound

        /// 刷新密钥列表与 GPG 探测状态的代次计数器，用于丢弃过期异步回写。
        @ObservationIgnored
        private var refreshGeneration: UInt64 = 0

        /// 打开编辑框时冻结捕获的原始档案基准；新建档案时为 `nil`。
        @ObservationIgnored
        let originalProfile: UserProfile?

        /// 用于判重的身份档案存储。
        @ObservationIgnored
        let profiles: UserProfilesStore

        /// 编辑中的档案与其它档案的重复项。
        var duplicate: UserProfileDuplicate? {
            profiles.duplicate(of: profile)
        }

        /// 对话框错误区显示的最终文案：优先显示实时判重错误，否则显示最近一次保存失败说明。
        var errorMessage: String? {
            duplicate?.message ?? saveError
        }

        /// 必填项非空且无重复时可提交（上次保存失败产生 `saveError` 后仍可直接点击重试）。
        var canSubmit: Bool {
            duplicate == nil
                && ![profile.title, profile.name, profile.email]
                .contains { $0.trimmingCharacters(in: .whitespaces).isEmpty }
        }

        /// 构造表单状态；编辑既有档案时自动冻结打开瞬间的原始基准快照。
        init(
            profile: UserProfile,
            profiles: UserProfilesStore,
            originalProfile: UserProfile? = nil,
            keys: [SigningKey] = []
        ) {
            self.profile = profile
            self.profiles = profiles
            self.originalProfile = originalProfile
                ?? profiles.items.first { $0.id == profile.id }
            self.keys = keys
        }

        /// 并发刷新本机签名密钥列表与 GPG 可用性，按代次丢弃过期或已取消的异步回写。
        func reloadSigningState(hosts: HostEngine) async {
            refreshGeneration &+= 1
            let generation = refreshGeneration
            let configured = await hosts.localConfiguredGPGProgram()

            guard !Task.isCancelled, generation == refreshGeneration else {
                return
            }

            async let loadedKeys = hosts.localSigningKeys(configuredProgram: configured)
            async let availability = hosts.resolveLocalGPG(configuredProgram: configured)

            let (resolvedKeys, resolvedAvailability) = await (loadedKeys, availability)

            guard !Task.isCancelled, generation == refreshGeneration else {
                return
            }

            configuredGPGProgram = configured
            keys = resolvedKeys
            gpgAvailability = resolvedAvailability
        }

        /// 新建 GPG 密钥后刷新本机密钥列表并选中新密钥；取消时保留原草稿与列表不改写。
        func applyCreatedGPGKey(
            _ key: SigningKey,
            hosts: HostEngine
        ) async -> CreateGPGKeyDialog.FormState.ApplyResult {
            await reloadSigningState(hosts: hosts)

            guard !Task.isCancelled else {
                return .notApplied(reason: .writeFailed, canRetry: true)
            }

            if !keys.contains(where: { $0.value == key.value }) {
                keys.insert(key, at: 0)
            }

            profile.signingKey = key.value
            return .applied
        }

        /// 提交当前输入；失败或编辑基准已失效时保留全部输入并记录错误文案，绝不触发 `close` 或复活已删记录。
        func submit(
            signingKey: String?,
            onSave: (UserProfile) throws -> Void,
            close: () -> Void
        ) {
            var saved = profile
            saved.title = profile.title.trimmingCharacters(in: .whitespaces)
            saved.signingKey = signingKey

            // 编辑既有档案时若内存快照已同步发现目标被删，直接报冲突，防止连续提交时经无基准回调复活记录。
            if let base = originalProfile, !profiles.items.contains(where: { $0.id == base.id }) {
                saveError = UserProfileSaveError.conflict.localizedErrorMessage
                return
            }

            do {
                try onSave(saved)
                saveError = nil
                close()
            } catch let error as UserProfileSaveError {
                saveError = error.localizedErrorMessage
            } catch {
                saveError = AppFailure(error: error, opening: false, location: nil, writing: true).message
            }
        }
    }

    /// 刷新本机签名密钥的主机引擎。
    let hosts: HostEngine

    /// 编辑中的表单状态。
    @State
    private var form: FormState

    /// 新建档案；否则是更新已有的档案。
    let isNew: Bool

    /// 保存回调。
    let onSave: (UserProfile) throws -> Void

    /// 关闭对话框。
    let close: () -> Void

    /// 打开时档案里的签名密钥；本机找不到它时仍作为一项留在菜单里。
    private let configuredKey: String?

    /// 对话框骨架里放标签右对齐的四行表单。
    var body: some View {
        DialogLayout(
            title: AppLocalization.text(isNew ? "profiles.create.title" : "profiles.update.title"),
            message: AppLocalization.text(isNew ? "profiles.create.message" : "profiles.update.message"),
            submitTitle: AppLocalization.text(isNew ? "profiles.create.submit" : "profiles.update.submit"),
            error: form.errorMessage,
            canSubmit: form.canSubmit,
            cancel: close,
            submit: {
                form.submit(
                    signingKey: selectedKey.wrappedValue,
                    onSave: onSave,
                    close: close
                )
            }
        ) {
            Grid(alignment: .leadingFirstTextBaseline, horizontalSpacing: 8, verticalSpacing: 8) {
                field("profiles.title", text: $form.profile.title)
                field("profiles.userName", text: $form.profile.name)
                field("profiles.email", text: $form.profile.email)
                signingKeyRow
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 20)
        }
        .onChange(of: form.profile) {
            form.saveError = nil
        }
        .task {
            await form.reloadSigningState(hosts: hosts)
        }
    }

    /// 以档案的副本创建编辑框。
    ///
    /// - Parameters:
    ///   - profile: 要编辑的档案。
    ///   - isNew: 是否新建档案。
    ///   - profiles: 身份档案存储。
    ///   - keys: 已列出的签名密钥。
    ///   - hosts: 读取本机签名密钥的主机引擎。
    ///   - onSave: 保存回调。
    ///   - close: 关闭对话框。
    init(
        profile: UserProfile,
        originalProfile: UserProfile? = nil,
        isNew: Bool,
        profiles: UserProfilesStore,
        keys: [SigningKey],
        hosts: HostEngine,
        onSave: @escaping (UserProfile) throws -> Void,
        close: @escaping () -> Void
    ) {
        self.hosts = hosts
        _form = State(
            initialValue: FormState(
                profile: profile,
                profiles: profiles,
                originalProfile: isNew ? nil : (originalProfile ?? profile),
                keys: keys
            )
        )
        self.isNew = isNew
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
        originalProfile: UserProfile? = nil,
        profiles: UserProfilesStore,
        keys: [SigningKey],
        hosts: HostEngine,
        in window: NSWindow?,
        callbacks: (save: (UserProfile) throws -> Void, closed: () -> Void)
    ) {
        guard let window else {
            return
        }

        let isNew = originalProfile == nil && !profiles.items.contains { $0.id == profile.id }

        DialogWindow.present(on: window) { close in
            UserProfileEditor(
                profile: profile,
                originalProfile: originalProfile,
                isNew: isNew,
                profiles: profiles,
                keys: keys,
                hosts: hosts,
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
    /// 本机找不到的已配置密钥，菜单里显示为不可选的一项。
    private var unknownKey: String? {
        configuredKey.flatMap { value in form.keys.contains { $0.matches(value) } ? nil : value }
    }

    /// 菜单的选中项：档案的密钥能对上本机的某把密钥时选中那一把，保存时写入它的完整写法。
    private var selectedKey: Binding<String?> {
        Binding(
            get: { form.profile.signingKey.map { value in form.keys.first { $0.matches(value) }?.value ?? value } },
            set: { form.profile.signingKey = $0 }
        )
    }

    /// 签名密钥的弹出菜单：本机的 OpenPGP 与 SSH 密钥、找不到的已配置密钥、不带密钥与底部 “新建 GPG 密钥…”；
    /// 即使本机尚无已有密钥也保持可交互，菜单项与弹出按钮不带密钥提示，但置灰的新建项始终带原因提示。
    private var signingKeyRow: some View {
        GridRow {
            Text(AppLocalization.text("profiles.signingKey"))
                .fixedSize()
                .gridColumnAlignment(.trailing)

            SigningKeyPopUp(
                keys: form.keys,
                unknown: unknownKey,
                selection: selectedKey,
                showsToolTips: false,
                createAction: SigningKeyPopUp.CreateAction(availability: form.gpgAvailability) {
                    presentCreateGPGKey()
                }
            )
            .accessibilityLabel(AppLocalization.text("profiles.signingKey"))
        }
    }

    /// 在当前档案编辑 sheet 之上打开新建 GPG 密钥对话框，生成成功后同步刷新列表并自动选中新密钥。
    private func presentCreateGPGKey() {
        let hosts = hosts
        let configured = form.configuredGPGProgram
        let form = form

        CreateGPGKeyDialog.present(
            name: form.profile.name,
            email: form.profile.email,
            repository: nil,
            operations: .local { request in
                try await hosts.createLocalGPGKey(request, configuredProgram: configured)
            },
            in: NSApp.keyWindow,
            onCreated: { [weak form] key in
                guard let form else {
                    return .notApplied(reason: .writeFailed, canRetry: true)
                }

                return await form.applyCreatedGPGKey(key, hosts: hosts)
            },
            onCancelAfterLocalCreate: { [weak form] in
                Task {
                    await form?.reloadSigningState(hosts: hosts)
                }
            }
        )
    }

    /// 一行标签与占满余下宽度、可见高 24 pt 的输入框；输入列至少从 145 开始，标签长时随之右移，头部文字跟着它。
    private func field(_ label: String, text: Binding<String>) -> some View {
        DialogFormRow(label: AppLocalization.text(label)) {
            SettingsTextField(text: text, label: AppLocalization.text(label))
                .frame(maxWidth: .infinity)
        }
    }
}
