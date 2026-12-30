import SpookyMacAdapters
import SwiftUI

// MARK: - GitSigningRows

/// Git Config 页的签名组：SSH 签名程序、GPG 程序、全局签名密钥、allowed signers 文件、签名开关与邮箱一致的检查。
///
/// 程序无效或密钥邮箱与提交人邮箱不一致时，控件右侧出现警告按钮，点按显示说明。
struct GitSigningRows: View {
    /// 签名组里需要说明的问题。
    enum Notice: Equatable {
        /// 配置的 GPG 程序不是可用的 GnuPG。
        case invalidGPG(String)

        /// GPG 程序是 GnuPG，但低于 ``GnuPGVersion/minimum``。
        case outdatedGPG(path: String, version: GnuPGVersion)

        /// 配置的 SSH 签名程序不存在或不能执行。
        case invalidSSH(String)

        /// 签名密钥的邮箱与全局提交人邮箱不一致。
        case emailMismatch(key: String, user: String)

        /// 说明的标题。
        var title: String {
            switch self {
            case .invalidGPG: AppLocalization.text("gitConfig.invalidGPG")
            case .outdatedGPG: AppLocalization.text("gitConfig.outdatedGPG")
            case .invalidSSH: AppLocalization.text("gitConfig.invalidSSH")
            case .emailMismatch: AppLocalization.text("gitConfig.emailMismatch")
            }
        }

        /// 说明的正文。
        var message: String {
            switch self {
            case .invalidGPG(let path):
                AppLocalization.text("gitConfig.invalidGPG.message", path)

            case .outdatedGPG(let path, let version):
                AppLocalization.text(
                    "gitConfig.outdatedGPG.message",
                    path,
                    version.description,
                    GnuPGVersion.minimum.description
                )

            case .invalidSSH(let path):
                AppLocalization.text("gitConfig.invalidSSH.message", path)

            case .emailMismatch(let key, let user):
                AppLocalization.text("gitConfig.emailMismatch.message", key, user)
            }
        }
    }

    /// 偏好键：签名密钥的邮箱与提交人邮箱不一致时给出警告。
    static let ensureEmailMatchKey = "ensureSigningKeyEmailMatches"

    /// 全局配置的读写状态。
    let model: GlobalGitConfigModel

    /// 签名密钥的邮箱与提交人邮箱不一致时给出警告。
    @AppStorage(Self.ensureEmailMatchKey)
    private var ensuresEmailMatch = true

    /// 本机找到的 gpg。
    @State
    var gpgPrograms: [String] = []

    /// 1Password 的 SSH 签名程序。
    @State
    var onePasswordSigner: String?

    /// 配置的 GPG 程序的问题；没有配置或满足要求时为 nil。
    @State
    private var gpgNotice: Notice?

    /// 正在显示的说明。
    @State
    var shownNotice: Notice?

    /// 依次排列的八行；弹出菜单占满控件列，警告按钮挂在控件右侧。
    var body: some View {
        SettingsRow(AppLocalization.text("gitConfig.sshProgram")) {
            sshProgramPicker
                .overlay(alignment: .trailing) { caution(sshNotice) }
        }

        SettingsRow(AppLocalization.text("gitConfig.gpgProgram")) {
            gpgProgramPicker
                .overlay(alignment: .trailing) { caution(gpgNotice) }
        }
        .padding(.top, SettingsFormLayout.popUpSpacing)

        SettingsRow {
            Text(AppLocalization.text("gitConfig.gpgProgram.minimum", GnuPGVersion.minimum.description))
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
                .settingsColumnWidth()
        }
        .padding(.top, SettingsFormLayout.rowSpacing)

        SettingsRow(AppLocalization.text("gitConfig.signingKey")) {
            signingKeyPicker
                .overlay(alignment: .trailing) { caution(mismatchNotice) }
        }
        .padding(.top, SettingsFormLayout.popUpAfterRowSpacing)

        SettingsRow {
            Text(AppLocalization.text("gitConfig.agentKeys"))
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
                .settingsColumnWidth()
        }
        .padding(.top, SettingsFormLayout.rowSpacing)

        SettingsRow(AppLocalization.text("gitConfig.allowedSigners")) {
            allowedSignersPicker
        }
        .padding(.top, SettingsFormLayout.popUpAfterRowSpacing)

        // 勾选框组与上方的弹出菜单相隔 12，组内相隔 6
        SettingsRow {
            Toggle(AppLocalization.text("gitConfig.signCommits"), isOn: signsCommits)
                .fixedSize(horizontal: false, vertical: true)
                .settingsColumnWidth()
        }
        .padding(.top, SettingsFormLayout.checkboxGroupSpacing)

        SettingsRow {
            Toggle(AppLocalization.text("gitConfig.ensureEmailMatch"), isOn: $ensuresEmailMatch)
                .fixedSize(horizontal: false, vertical: true)
                .settingsColumnWidth()
        }
        .padding(.top, SettingsFormLayout.checkboxSpacing)
        .alert(
            shownNotice?.title ?? "",
            isPresented: Binding(get: { shownNotice != nil }, set: { if !$0 { shownNotice = nil } }),
            presenting: shownNotice
        ) { _ in
            Button(AppLocalization.text("action.ok")) { shownNotice = nil }
        } message: { notice in
            Text(notice.message)
        }
        .task(id: model.configuration.effectiveGPGProgram) {
            onePasswordSigner = SigningPrograms.onePasswordSigner

            async let availability: Void = model.reloadGPGAvailability()
            async let keysRefresh: Void = model.reloadKeys()

            // 菜单只列满足最低版本的 GnuPG
            var supported: [String] = []

            for program in SigningPrograms.gpgPrograms() where await Self.gpgNotice(for: program) == nil {
                supported.append(program)
            }

            let resolvedNotice = await Self.gpgNotice(for: model.configuration.effectiveGPGProgram)
            _ = await (availability, keysRefresh)

            guard !Task.isCancelled else {
                return
            }

            gpgPrograms = supported
            gpgNotice = resolvedNotice
        }
    }

    /// GPG 程序的问题：与 `SigningKeys.resolveLocalGPG` 共用判定规则，支持绝对路径、`~` 路径与搜索目录内的裸命令名。
    ///
    /// - Parameters:
    ///   - program: 配置或选中的程序路径或裸命令名，可以用 `~` 开头。
    ///   - searchPaths: 查找裸命令名的搜索目录列表，默认与本机 GPG 探测一致。
    /// - Returns: 没有程序或满足要求时为 nil。
    static func gpgNotice(
        for program: String?,
        searchPaths: [String] = SigningKeys.searchPaths
    ) async -> Notice? {
        guard
            let trimmed = program?.trimmingCharacters(in: .whitespacesAndNewlines),
            !trimmed.isEmpty
        else {
            return nil
        }

        switch await SigningKeys.resolveLocalGPG(configuredProgram: trimmed, searchPaths: searchPaths) {
        case .available:
            return nil

        case .outdated(_, let version):
            return .outdatedGPG(path: trimmed, version: version)

        case .invalidConfiguredProgram, .notFound:
            return .invalidGPG(trimmed)
        }
    }
}

// MARK: - Private

extension GitSigningRows {
    /// 配置的 SSH 签名程序不能执行时的说明。
    private var sshNotice: Notice? {
        guard
            let program = model.configuration.sshProgram,
            !FileManager.default.isExecutableFile(atPath: HomePath.expanded(program))
        else {
            return nil
        }

        return .invalidSSH(program)
    }

    /// 打开检查时，OpenPGP 签名密钥的邮箱与全局提交人邮箱不一致的说明。
    private var mismatchNotice: Notice? {
        guard
            ensuresEmailMatch,
            let configured = model.configuration.signingKey,
            let user = model.configuration.userEmail,
            let signer = model.keys.first(where: { $0.format == .openpgp && $0.matches(configured) })?.signer,
            let open = signer.lastIndex(of: "<"),
            let close = signer.lastIndex(of: ">"),
            open < close
        else {
            return nil
        }

        let email = String(signer[signer.index(after: open) ..< close])
        return email.caseInsensitiveCompare(user) == .orderedSame ? nil : .emailMismatch(key: email, user: user)
    }

    /// 提交时签名，写 `commit.gpgsign`。
    private var signsCommits: Binding<Bool> {
        Binding(
            get: { model.configuration.signsCommits },
            set: { enabled in
                Task { await model.write([(GlobalGitConfiguration.Key.signsCommits, enabled ? "true" : "false")]) }
            }
        )
    }

    /// 控件右侧 8 pt 外的黄色警告按钮；没有问题时不占位置。
    @ViewBuilder
    private func caution(_ notice: Notice?) -> some View {
        if let notice {
            Button {
                shownNotice = notice
            } label: {
                Image(systemName: "exclamationmark.triangle.fill")
                    .foregroundStyle(.yellow)
            }
            .buttonStyle(.borderless)
            .help(notice.title)
            .accessibilityLabel(notice.title)
            .alignmentGuide(.trailing) { $0[.leading] - 8 }
        }
    }
}
