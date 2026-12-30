import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - Pickers

extension GitSigningRows {
    /// SSH 签名程序：系统的 ssh-keygen（不写配置）、装了 1Password 时它的签名程序，以及配置里的其它程序。
    var sshProgramPicker: some View {
        let configured = model.configuration.sshProgram
        let programs = [onePasswordSigner, configured].compactMap(\.self).reduce(into: [String]()) { result, path in
            if !result.contains(path) {
                result.append(path)
            }
        }

        return Picker("", selection: configBinding(GlobalGitConfiguration.Key.sshProgram, value: configured)) {
            Text(AppLocalization.text("gitConfig.sshProgram.system"))
                .tag("")

            ForEach(programs, id: \.self) { path in
                Text(
                    path == onePasswordSigner
                        ? AppLocalization.text("gitConfig.sshProgram.onePassword")
                        : HomePath.abbreviated(path)
                )
                .tag(path)
            }
        }
        .labelsHidden()
        .settingsColumnWidth()
        .help(configured ?? "")
        .accessibilityLabel(AppLocalization.text("gitConfig.sshProgram"))
    }

    /// 当前全局配置生效的 OpenPGP 签名程序路径（统一消费 `effectiveGPGProgram`）。
    var selectedGPGProgram: String? {
        model.configuration.effectiveGPGProgram
    }

    /// GPG 程序下拉菜单展示的候选程序列表：本机已发现的可用版本加上当前生效的自定义程序。
    var gpgProgramOptions: [String] {
        gpgPrograms + (selectedGPGProgram.map { gpgPrograms.contains($0) ? [] : [$0] } ?? [])
    }

    /// GPG 程序：没有配置时的说明、本机找到的 gpg、配置里的其它程序，最后是选择其它程序。
    var gpgProgramPicker: some View {
        let configured = selectedGPGProgram
        let programs = gpgProgramOptions

        return Picker("", selection: gpgProgramBinding(value: configured)) {
            Text(AppLocalization.text(gpgPrograms.isEmpty ? "gitConfig.gpgProgram.notFound" : "gitConfig.gpgProgram.none"))
                .tag("")

            ForEach(programs, id: \.self) { path in
                Text(HomePath.abbreviated(path))
                    .tag(path)
            }

            Divider()

            Text(AppLocalization.text("gitConfig.gpgProgram.select"))
                .tag(SigningPrograms.chooseTag)
        }
        .labelsHidden()
        .settingsColumnWidth()
        .help(configured ?? "")
        .accessibilityLabel(AppLocalization.text("gitConfig.gpgProgram"))
    }

    /// 全局签名密钥：本机的 OpenPGP 与 SSH 密钥、本机找不到的已配置密钥，最后是不带密钥；选中后同时写入签名格式。
    var signingKeyPicker: some View {
        let configured = model.configuration.signingKey
        let unknown = configured.flatMap { value in model.keys.contains { $0.matches(value) } ? nil : value }

        let selection = Binding<String?>(
            get: { configured.map { value in model.keys.first { $0.matches(value) }?.value ?? value } },
            set: { key in
                let entries: [(key: String, value: String?)] =
                    if let key {
                        [
                            (GlobalGitConfiguration.Key.signingKey, key),
                            (GlobalGitConfiguration.Key.signingFormat, SigningFormat(key: key).rawValue),
                        ]
                    } else {
                        [(GlobalGitConfiguration.Key.signingKey, nil)]
                    }

                Task { await model.write(entries) }
            }
        )

        return SigningKeyPopUp(
            keys: model.keys,
            unknown: unknown,
            selection: selection,
            createAction: SigningKeyPopUp.CreateAction(availability: model.gpgAvailability) {
                presentCreateGPGKey()
            }
        )
        .settingsColumnWidth()
        .accessibilityLabel(AppLocalization.text("gitConfig.signingKey"))
    }

    /// allowed signers 文件：不使用、`~/.ssh/allowed_signers`、配置里的其它文件，最后是选择文件。
    var allowedSignersPicker: some View {
        let configured = model.configuration.allowedSignersFile
        let files = SigningPrograms.allowedSignersFiles(configured: configured)

        return Picker("", selection: choosingBinding(GlobalGitConfiguration.Key.allowedSignersFile, value: configured)) {
            Text(AppLocalization.text("gitConfig.allowedSigners.none"))
                .tag("")

            ForEach(files, id: \.self) { path in
                Text(HomePath.abbreviated(HomePath.expanded(path)))
                    .tag(path)
            }

            Divider()

            Text(AppLocalization.text("gitConfig.allowedSigners.select"))
                .tag(SigningPrograms.chooseTag)
        }
        .labelsHidden()
        .settingsColumnWidth()
        .help(configured ?? "")
        .accessibilityLabel(AppLocalization.text("gitConfig.allowedSigners"))
    }

    /// 生成更新全局 GPG 程序的原子写入项：同步清除可能遮蔽生效值的 `gpg.openpgp.program`，再写入或清除 `gpg.program`。
    static func gpgProgramWriteEntries(for selected: String) -> [(key: String, value: String?)] {
        [
            (GlobalGitConfiguration.Key.gpgOpenpgpProgram, nil),
            (GlobalGitConfiguration.Key.gpgProgram, selected.isEmpty ? nil : selected),
        ]
    }

    /// 应用 GPG 程序选择：同一次事务清除遮蔽的 `gpg.openpgp.program` 并写入或清除 `gpg.program`。
    func applyGPGProgramSelection(_ selected: String) async {
        await model.write(Self.gpgProgramWriteEntries(for: selected))
    }

    /// 在设置窗口上打开新建 GPG 密钥对话框，生成成功后核对观察基准并写入全局签名密钥与格式。
    private func presentCreateGPGKey() {
        let model = model
        var initialBaseline: GlobalSigningBaseline? = model.captureSigningBaseline()

        CreateGPGKeyDialog.present(
            name: model.configuration.userName ?? "",
            email: model.configuration.userEmail ?? "",
            repository: nil,
            operations: .local { request in
                try await model.createLocalGPGKey(request)
            },
            in: NSApp.keyWindow,
            onCreated: { key in
                let baseline = initialBaseline ?? model.captureSigningBaseline()
                initialBaseline = nil
                return await model.selectCreatedGPGKey(key, expectedBaseline: baseline)
            },
            onCancelAfterLocalCreate: {
                Task {
                    await model.reloadKeys()
                }
            }
        )
    }

    /// 选中即写入的绑定：空字符串删除这个键。
    ///
    /// - Parameters:
    ///   - key: 配置键。
    ///   - value: 当前的值。
    private func configBinding(_ key: String, value: String?) -> Binding<String> {
        Binding(
            get: { value ?? "" },
            set: { selected in
                Task { await model.write([(key, selected.isEmpty ? nil : selected)]) }
            }
        )
    }

    /// 带 “选择文件” 一项的绑定：选中它时打开面板，选好的文件写进配置，菜单仍显示原来的值。
    ///
    /// - Parameters:
    ///   - key: 配置键。
    ///   - value: 当前的值。
    private func choosingBinding(_ key: String, value: String?) -> Binding<String> {
        let binding = configBinding(key, value: value)

        return Binding(
            get: { binding.wrappedValue },
            set: { selected in
                guard selected == SigningPrograms.chooseTag else {
                    binding.wrappedValue = selected
                    return
                }

                MenuAction.afterDismissal { [weak window = NSApp.keyWindow] in
                    SigningPrograms.chooseFile(on: window ?? NSApp.keyWindow) {
                        binding.wrappedValue = $0
                    }
                }
            }
        )
    }

    /// GPG 程序的绑定：选中 “选择…” 时打开面板；选好的文件是低于最低版本的 GnuPG 时说明原因、不写进配置，
    /// 其它文件照常写入，不是 GnuPG 时由警告按钮提示。修改或清空时同步清除遮蔽的 `gpg.openpgp.program`。
    ///
    /// - Parameter value: 当前生效的值。
    private func gpgProgramBinding(value: String?) -> Binding<String> {
        Binding(
            get: { value ?? "" },
            set: { selected in
                guard selected == SigningPrograms.chooseTag else {
                    Task { await applyGPGProgramSelection(selected) }
                    return
                }

                MenuAction.afterDismissal { [weak window = NSApp.keyWindow] in
                    SigningPrograms.chooseFile(on: window ?? NSApp.keyWindow) { path in
                        Task {
                            let notice = await Self.gpgNotice(for: path)

                            if case .outdatedGPG = notice {
                                shownNotice = notice
                            } else {
                                await applyGPGProgramSelection(path)
                            }
                        }
                    }
                }
            }
        )
    }
}
