import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - RepositoryGeneralSettings

/// 仓库设置的 General 段：名称、路径、服务器仓库的本机目录、描述与提交人身份，以及提交签名。
///
/// 配置只写进这个仓库的本地配置；本仓库没有设置的项沿用全局设置。
struct RepositoryGeneralSettings: View {
    /// 对话框里编辑的项。
    enum Editor {
        /// 仓库描述。
        case description

        /// 提交人身份。
        case identity

        /// 服务器仓库的 allowed signers 文件，填写服务器上的路径。
        case allowedSigners
    }

    /// 服务器仓库在 Allowed Signers File 菜单里列出的文件，由服务器上的 Git 展开 `~`。
    private static let serverAllowedSigners = "~/.ssh/allowed_signers"

    /// 所在窗口的会话。
    let session: RepositorySession

    /// 本地配置与规则文件。
    let settings: RepositorySettings

    /// 描述与提交人身份。
    let summary: RepositorySummary

    /// 本机的签名密钥，供 Signing Key 菜单列出。
    @State
    private var keys: [SigningKey] = []

    /// 本机 GPG 探测状态，决定菜单底部 “新建 GPG 密钥…” 项是否可用及提示文案。
    @State
    private var gpgAvailability = LocalGPGAvailability.notFound

    /// 当前仓库创建与列举密钥所使用的本机 `gpg.program`（本机仓库取仓库生效配置，服务器仓库取本机全局配置）。
    @State
    private var localGPGProgram: String?

    /// 刷新签名密钥与 GPG 可用性的代次计数器，用于丢弃仓库切换或并发触发产生的过期回写。
    @State
    private var signingRefreshGeneration: UInt64 = 0

    /// 两组设置依次排列。
    var body: some View {
        generalRows

        signingRows
    }
}

// MARK: - Rows

extension RepositoryGeneralSettings {
    /// 名称、带主机前缀的路径、服务器仓库在这台 Mac 上的本机目录、描述与提交人身份。
    @ViewBuilder
    private var generalRows: some View {
        RemoteSettingsGroup(title: AppLocalization.text("repositorySettings.general"))

        RemoteSettingRow(label: AppLocalization.text("repositorySettings.name"), value: session.repository?.name ?? "")

        RemoteSettingRow(label: AppLocalization.text("repositorySettings.path"), location: session.repository)

        if session.repository?.host != nil {
            RepositoryLocalLocationRow(session: session)
        }

        RemoteSettingRow(
            label: AppLocalization.text("bookmarks.detail.description"),
            value: summary.description?.trimmingCharacters(in: .newlines) ?? "",
            actions: [
                action("bookmarks.detail.edit") { edit(.description, in: session.presentingWindow) },
            ]
        )

        identityRow
    }

    /// 提交人身份：点头像换用或新建身份档案，Edit 把姓名与邮箱写进本地配置。
    private var identityRow: some View {
        IdentitySettingRow(
            identity: summary.committer,
            isMenuEnabled: true,
            actions: [
                action("bookmarks.detail.edit") { edit(.identity, in: session.presentingWindow) },
            ]
        ) {
            IdentityProfileMenu(
                name: summary.committer?.name ?? "",
                email: summary.committer?.email ?? "",
                signingKey: summary.signingKey,
                keys: keys,
                canApply: session.canWrite,
                profiles: session.engine.userProfiles,
                apply: session.applyProfile
            )
        }
    }

    /// 是否签名提交，以及签名密钥与 allowed signers 文件的弹出菜单，选中即写进本地配置。
    @ViewBuilder
    private var signingRows: some View {
        RemoteSettingsGroup(title: AppLocalization.text("repositorySettings.signing"))

        RepositorySettingToggle(
            label: AppLocalization.text("repositorySettings.signing"),
            title: AppLocalization.text("repositorySettings.signCommits"),
            isOn: settings.signsCommits ?? session.commitConfiguration?.signsCommits ?? false,
            isEnabled: session.canWrite
        ) { isOn in
            setConfig(RepositorySettings.Key.signsCommits, to: isOn ? "true" : "false")
        }

        RepositorySettingMenu(
            label: AppLocalization.text("repositorySettings.signingKey"),
            isEnabled: session.canWrite
        ) {
            signingKeyPicker
        }
        .task(id: session.repository) {
            await reloadSigningState()
        }

        RepositorySettingMenu(
            label: AppLocalization.text("repositorySettings.allowedSigners"),
            isEnabled: session.canWrite
        ) {
            allowedSignersPicker
        }
    }
}

// MARK: - Signing Menus

extension RepositoryGeneralSettings {
    /// 签名密钥：本机的 GPG 与 SSH 密钥、本机找不到的已配置密钥，最后是不带密钥；选中密钥时同时写入签名格式。
    private var signingKeyPicker: some View {
        let configured = settings.signingKey
        let unknown = configured.flatMap { value in keys.contains { $0.matches(value) } ? nil : value }

        let selection = Binding<String?>(
            get: { configured.map { value in keys.first { $0.matches(value) }?.value ?? value } },
            set: { key in
                session.perform(.setSigningKey(key))
            }
        )

        return SigningKeyPopUp(
            keys: keys,
            unknown: unknown,
            selection: selection,
            createAction: SigningKeyPopUp.CreateAction(availability: gpgAvailability) {
                presentCreateGPGKey()
            }
        )
    }

    /// allowed signers 文件：不使用、找到的文件与配置里的其它文件，最后是选择文件。
    ///
    /// 本机仓库写本机的路径，Select 打开文件面板；服务器仓库的文件在服务器上，Select 打开输入路径的对话框。
    private var allowedSignersPicker: some View {
        let configured = settings.allowedSignersFile
        let isServer = session.repository?.host != nil
        let files: [String] =
            if isServer {
                [Self.serverAllowedSigners]
                    + [configured].compactMap(\.self).filter { $0 != Self.serverAllowedSigners }
            } else {
                SigningPrograms.allowedSignersFiles(configured: configured)
            }

        let selection = Binding<String>(
            get: { configured ?? "" },
            set: { selected in
                guard selected == SigningPrograms.chooseTag else {
                    setConfig(RepositorySettings.Key.allowedSignersFile, to: selected.isEmpty ? nil : selected)
                    return
                }

                MenuAction.afterDismissal { [weak window = NSApp.keyWindow] in
                    chooseAllowedSigners(isServer: isServer, on: window)
                }
            }
        )

        return Picker("", selection: selection) {
            Text(AppLocalization.text("gitConfig.allowedSigners.none"))
                .tag("")

            ForEach(files, id: \.self) { path in
                Text(isServer ? path : HomePath.abbreviated(HomePath.expanded(path)))
                    .tag(path)
            }

            Divider()

            Text(AppLocalization.text("gitConfig.allowedSigners.select"))
                .tag(SigningPrograms.chooseTag)
        }
        .help(configured ?? "")
    }

    /// 选择 allowed signers 文件：本机仓库打开文件面板，服务器仓库打开输入服务器上路径的对话框。
    private func chooseAllowedSigners(isServer: Bool, on window: NSWindow?) {
        guard !isServer else {
            edit(.allowedSigners, in: session.presentingWindow ?? window ?? NSApp.keyWindow)
            return
        }

        SigningPrograms.chooseFile(on: window ?? session.presentingWindow ?? NSApp.keyWindow) {
            setConfig(RepositorySettings.Key.allowedSignersFile, to: $0)
        }
    }
}

// MARK: - Dialogs

extension RepositoryGeneralSettings {
    /// 在仓库窗口上以 sheet 打开编辑一项的对话框；没有窗口时不打开。
    ///
    /// - Parameters:
    ///   - editor: 编辑的项。
    ///   - window: 仓库窗口。
    func edit(_ editor: Editor, in window: NSWindow?) {
        guard let window else {
            return
        }

        DialogWindow.present(on: window) { close in
            dialog(for: editor, close: close)
        }
    }

    /// 编辑一项的对话框；提交后写进仓库，结束后设置页重新读取。
    @ViewBuilder
    private func dialog(for editor: Editor, close: @escaping () -> Void) -> some View {
        switch editor {
        case .description:
            EditDescriptionDialog(text: summary.description ?? "", close: close) { text in
                session.perform(.setRepositoryDescription(text))
            }

        case .identity:
            EditIdentityDialog(
                name: summary.committer?.name ?? "",
                email: summary.committer?.email ?? "",
                close: close
            ) { name, email in
                session.perform(.applyIdentity(name: name, email: email))
            }

        case .allowedSigners:
            SettingValueDialog(
                label: AppLocalization.text("repositorySettings.allowedSigners"),
                value: settings.allowedSignersFile ?? "",
                problem: { _ in nil },
                close: close
            ) { value in
                setConfig(RepositorySettings.Key.allowedSignersFile, to: value)
            }
        }
    }
}

// MARK: - GPG Key Creation

extension RepositoryGeneralSettings {
    /// 核对目标仓库未切换并等待单事务写入 `user.signingkey` 与 `gpg.format = openpgp` 真实落盘后返回写回结局。
    ///
    /// - Parameters:
    ///   - key: 新建完成的 OpenPGP 签名密钥。
    ///   - expectedRepository: 打开新建对话框时冻结的目标仓库位置。
    ///   - session: 当前窗口的仓库会话。
    /// - Returns: 配置写回处置结果；仓库切换不可重试，不可写、撤回或写入失败可重试。
    static func applyCreatedSigningKey(
        _ key: SigningKey,
        expectedRepository: RepositoryLocation,
        session: RepositorySession
    ) async -> CreateGPGKeyDialog.FormState.ApplyResult {
        await session.applySigningKey(key.value, expectedRepository: expectedRepository)
    }

    /// 核对目标仓库未切换后预检服务器 GPG 程序与最低版本。
    static func checkRemoteGPG(
        expectedRepository: RepositoryLocation,
        session: RepositorySession
    ) async throws -> GnuPGVersion {
        guard session.repository == expectedRepository else {
            throw GPGKeyCreationError.remoteUnavailable
        }

        return try await session.checkRemoteGPG()
    }

    /// 核对目标仓库未切换后将本机私钥导出并导入服务器。
    static func importLocalGPGKeyToRemote(
        fingerprint: String,
        passphrase: String,
        configuredLocalProgram: String?,
        expectedRepository: RepositoryLocation,
        session: RepositorySession
    ) async throws {
        guard session.repository == expectedRepository else {
            throw GPGKeyCreationError.remoteUnavailable
        }

        try await session.importLocalGPGKeyToRemote(
            fingerprint: fingerprint,
            passphrase: passphrase,
            configuredLocalProgram: configuredLocalProgram
        )
    }

    /// 核对目标仓库未切换后仅为已导入服务器的 GPG 密钥补写 `ultimate` 信任度。
    static func trustRemoteGPGKey(
        fingerprint: String,
        expectedRepository: RepositoryLocation,
        session: RepositorySession
    ) async throws {
        guard session.repository == expectedRepository else {
            throw GPGKeyCreationError.remoteUnavailable
        }

        try await session.trustRemoteGPGKey(fingerprint: fingerprint)
    }

    /// 按当前仓库类型解析本机 GPG 程序、探测可用性并刷新签名密钥列表；仓库切换、并发触发或取消时丢弃过期回写。
    private func reloadSigningState() async {
        signingRefreshGeneration &+= 1
        let generation = signingRefreshGeneration
        let expectedRepository = session.repository

        let configuredProgram: String? =
            if expectedRepository?.host == nil {
                await session.effectiveGPGProgram()
            } else {
                await session.engine.hosts.localConfiguredGPGProgram()
            }

        guard
            !Task.isCancelled,
            generation == signingRefreshGeneration,
            session.repository == expectedRepository
        else {
            return
        }

        async let loadedKeys = session.localSigningKeys(configuredProgram: configuredProgram)
        async let availability = session.resolveLocalGPG(configuredProgram: configuredProgram)

        let (resolvedKeys, resolvedAvailability) = await (loadedKeys, availability)

        guard
            !Task.isCancelled,
            generation == signingRefreshGeneration,
            session.repository == expectedRepository
        else {
            return
        }

        localGPGProgram = configuredProgram
        keys = resolvedKeys
        gpgAvailability = resolvedAvailability
    }

    /// 在仓库窗口上打开新建 GPG 密钥对话框，冻结当前仓库快照与本机生效的 OpenPGP 程序配置。
    private func presentCreateGPGKey() {
        guard let targetRepository = session.repository else {
            return
        }

        let configuredProgram = localGPGProgram
        let isServer = targetRepository.host != nil
        let session = session

        let operations: CreateGPGKeyDialog.FormState.Operations =
            if isServer {
                .server(
                    checkRemoteGPG: {
                        try await Self.checkRemoteGPG(expectedRepository: targetRepository, session: session)
                    },
                    createLocalKey: { request in
                        try await session.createLocalGPGKey(request, configuredProgram: configuredProgram)
                    },

                    importToRemote: { fingerprint, passphrase in
                        try await Self.importLocalGPGKeyToRemote(
                            fingerprint: fingerprint,
                            passphrase: passphrase,
                            configuredLocalProgram: configuredProgram,
                            expectedRepository: targetRepository,
                            session: session
                        )
                    },
                    trustRemoteKey: { fingerprint in
                        try await Self.trustRemoteGPGKey(
                            fingerprint: fingerprint,
                            expectedRepository: targetRepository,
                            session: session
                        )
                    }
                )
            } else {
                .local { request in
                    try await session.createLocalGPGKey(request, configuredProgram: configuredProgram)
                }
            }

        CreateGPGKeyDialog.present(
            name: summary.committer?.name ?? "",
            email: summary.committer?.email ?? "",
            repository: targetRepository,
            operations: operations,
            in: session.presentingWindow ?? NSApp.keyWindow,
            onCreated: { key in
                Task {
                    await reloadSigningState()
                }

                return await Self.applyCreatedSigningKey(key, expectedRepository: targetRepository, session: session)
            },
            onCancelAfterLocalCreate: {
                Task {
                    await reloadSigningState()
                }
            }
        )
    }
}

// MARK: - Private

extension RepositoryGeneralSettings {
    /// 一行的操作按钮；仓库不可写时禁用。
    private func action(_ title: String, perform: @escaping () -> Void) -> RemoteSettingAction {
        RemoteSettingAction(title: AppLocalization.text(title), isEnabled: session.canWrite, perform: perform)
    }

    /// 写入或删除本地配置的一项。
    private func setConfig(_ key: String, to value: String?) {
        session.perform(.setLocalConfig(key: key, value: value))
    }
}

// MARK: - RepositorySettingToggle

/// 设置表格里的一个勾选框：标签列的标签与值列里带标题的勾选框。
private struct RepositorySettingToggle: View {
    /// 左侧标签。
    let label: String

    /// 勾选框的标题。
    let title: String

    /// 当前是否勾选。
    let isOn: Bool

    /// 仓库不可写时禁用。
    let isEnabled: Bool

    /// 勾选状态改变。
    let change: @MainActor (Bool) -> Void

    /// 标签与勾选框横向排列。
    var body: some View {
        SettingTableRow(label: label) {
            Toggle(title, isOn: Binding(get: { isOn }, set: change))
                .toggleStyle(.checkbox)
                .disabled(!isEnabled)

            Spacer(minLength: 0)
        }
    }
}

// MARK: - RepositorySettingMenu

/// 设置表格里的一个弹出菜单：标签列的标签与值列里按内容定宽的弹出菜单，最宽到行的右端，再宽时截短标题。
private struct RepositorySettingMenu<Content: View>: View {
    /// 左侧标签，也是弹出菜单的辅助功能名称。
    let label: String

    /// 仓库不可写时禁用。
    let isEnabled: Bool

    /// 弹出菜单。
    @ViewBuilder
    let menu: () -> Content

    /// 标签与弹出菜单横向排列。
    var body: some View {
        SettingTableRow(label: label) {
            ContentFittingWidth {
                menu()
                    .labelsHidden()
                    .disabled(!isEnabled)
                    .accessibilityLabel(label)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

// MARK: - ContentFittingWidth

/// 弹出菜单按内容定宽的排布：宽度取最宽一项的宽度，比提议的宽度宽时收到提议的宽度。
private struct ContentFittingWidth: Layout {
    /// 弹出菜单在收窄后的提议下排出来的尺寸。
    func sizeThatFits(
        proposal: ProposedViewSize,
        subviews: Subviews,
        cache _: inout ()
    ) -> CGSize {
        guard let menu = subviews.first else {
            return .zero
        }

        let ideal = menu.sizeThatFits(.unspecified).width

        return menu.sizeThatFits(
            ProposedViewSize(width: min(ideal, proposal.width ?? ideal), height: proposal.height)
        )
    }

    /// 弹出菜单靠左、纵向居中，宽度是排好的宽度。
    func placeSubviews(
        in bounds: CGRect,
        proposal _: ProposedViewSize,
        subviews: Subviews,
        cache _: inout ()
    ) {
        subviews.first?.place(
            at: CGPoint(x: bounds.minX, y: bounds.midY),
            anchor: .leading,
            proposal: ProposedViewSize(bounds.size)
        )
    }
}
