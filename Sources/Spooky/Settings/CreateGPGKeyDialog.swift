import AppKit
import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - CreateGPGKeyDialog

/// 新建 GPG 签名密钥的对话框：预填提交人姓名与邮箱，支持可选口令及默认收起的算法与有效期折叠区。
///
/// 服务器仓库在标题下展示带主机前缀的仓库位置，并在说明中标明会同步导入服务器；
/// 本机生成成功但导入服务器、配置信任度或回写目标配置失败时锁定字段，按阶段切换对应重试动作。
struct CreateGPGKeyDialog: View {
    /// 可观察的表单与阶段状态。
    @State
    private var form: FormState

    /// 关闭对话框。
    let close: () -> Void

    /// 对话框骨架：头部、四行输入表单、默认收起的 Options 折叠区与底栏进度。
    var body: some View {
        let messageKey = form.isServer ? "signing.createGPGKey.message.server" : "signing.createGPGKey.message.local"
        let inputFingerprint = [
            form.name,
            form.email,
            form.passphrase,
            form.confirmPassphrase,
            form.algorithm.rawValue,
            form.expiration.rawValue,
        ]

        DialogLayout(
            title: AppLocalization.text("signing.createGPGKey.title"),
            message: AppLocalization.text(messageKey),
            repository: form.repository,
            inputColumn: 148,
            submitTitle: form.submitTitle,
            error: form.errorMessage,
            progress: form.progressMessage,
            canSubmit: form.canSubmit,
            submitting: form.isSubmitting,
            cancel: form.showsCancelButton ? { form.cancel(close: close) } : nil,
            submit: { form.submit(close: close) }
        ) {
            formContent
        } options: {
            optionsContent
        }
        .onChange(of: inputFingerprint) { form.clearSubmissionError() }
        .onDisappear { form.cleanupOnDisappear() }
    }

    /// 创建新建 GPG 密钥对话框。
    ///
    /// - Parameters:
    ///   - form: 表单与阶段状态。
    ///   - close: 关闭对话框的回调。
    init(form: FormState, close: @escaping () -> Void) {
        _form = State(initialValue: form)
        self.close = close
    }
}

// MARK: - Layout

extension CreateGPGKeyDialog {
    /// 主内容区的姓名、邮箱、可选口令与确认口令四行表单。
    private var formContent: some View {
        DialogForm {
            DialogFormRow(label: AppLocalization.text("signing.createGPGKey.name")) {
                TextField("", text: $form.name)
                    .disabled(form.isFormLocked)
                    .accessibilityLabel(AppLocalization.text("signing.createGPGKey.name"))
            }

            DialogFormRow(label: AppLocalization.text("signing.createGPGKey.email")) {
                TextField("", text: $form.email)
                    .disabled(form.isFormLocked)
                    .accessibilityLabel(AppLocalization.text("signing.createGPGKey.email"))
            }

            passphraseRows
        }
    }

    /// 口令与确认口令两行安全输入框。
    @ViewBuilder
    private var passphraseRows: some View {
        DialogFormRow(label: AppLocalization.text("signing.createGPGKey.passphrase")) {
            SecureField(
                "",
                text: $form.passphrase,
                prompt: Text(AppLocalization.text("signing.createGPGKey.passphrase.placeholder"))
            )
            .disabled(form.isFormLocked)
            .accessibilityLabel(AppLocalization.text("signing.createGPGKey.passphrase"))
        }

        DialogFormRow(label: AppLocalization.text("signing.createGPGKey.confirmPassphrase")) {
            SecureField("", text: $form.confirmPassphrase)
                .disabled(form.isFormLocked)
                .accessibilityLabel(AppLocalization.text("signing.createGPGKey.confirmPassphrase"))
        }
    }

    /// 默认收起的 Options 折叠区：算法与有效期选择。
    private var optionsContent: some View {
        DialogForm {
            DialogFormRow(label: AppLocalization.text("signing.createGPGKey.algorithm")) {
                algorithmPicker
            }

            DialogFormRow(label: AppLocalization.text("signing.createGPGKey.expiration")) {
                expirationPicker
            }
        }
    }

    /// 密钥算法下拉菜单。
    private var algorithmPicker: some View {
        Picker("", selection: $form.algorithm) {
            Text(AppLocalization.text("signing.createGPGKey.algorithm.rsa"))
                .tag(GPGKeyAlgorithm.rsa4096)

            Text(AppLocalization.text("signing.createGPGKey.algorithm.eddsa"))
                .tag(GPGKeyAlgorithm.ed25519)
        }
        .labelsHidden()
        .flexibleButtonSizing()
        .disabled(form.isFormLocked)
        .accessibilityLabel(AppLocalization.text("signing.createGPGKey.algorithm"))
    }

    /// 密钥有效期下拉菜单。
    private var expirationPicker: some View {
        Picker("", selection: $form.expiration) {
            Text(AppLocalization.text("signing.createGPGKey.expiration.never"))
                .tag(GPGKeyExpiration.never)

            Text(AppLocalization.text("signing.createGPGKey.expiration.oneYear"))
                .tag(GPGKeyExpiration.oneYear)

            Text(AppLocalization.text("signing.createGPGKey.expiration.twoYears"))
                .tag(GPGKeyExpiration.twoYears)
        }
        .labelsHidden()
        .flexibleButtonSizing()
        .disabled(form.isFormLocked)
        .accessibilityLabel(AppLocalization.text("signing.createGPGKey.expiration"))
    }
}

// MARK: - Presenting

extension CreateGPGKeyDialog {
    /// 在目标窗口（或其当前挂接的 sheet）之上以 sheet 呈现新建 GPG 密钥对话框。
    ///
    /// - Parameters:
    ///   - name: 预填提交人姓名。
    ///   - email: 预填提交人邮箱。
    ///   - repository: 所属仓库位置；全局设置与身份档案场景为 nil。
    ///   - operations: 本机生成与服务器导入操作集合。
    ///   - window: 发起弹窗的窗口；若有挂接的 sheet，将挂在该 sheet 之上。
    ///   - onCreated: 密钥创建（含服务器导入）完成后的配置应用回调，返回配置写回处置结果。
    ///   - onCancelAfterLocalCreate: 本机已创建密钥但未完成收尾关闭时的本地密钥刷新回调。
    @MainActor
    static func present(
        name: String,
        email: String,
        repository: RepositoryLocation?,
        operations: FormState.Operations,
        in window: NSWindow?,
        onCreated: @escaping @MainActor (SigningKey) async -> FormState.ApplyResult,
        onCancelAfterLocalCreate: @escaping @MainActor () -> Void = { }
    ) {
        guard let window else {
            return
        }

        let hostWindow = window.attachedSheet ?? window

        DialogWindow.present(on: hostWindow) { close in
            CreateGPGKeyDialog(
                form: FormState(
                    name: name,
                    email: email,
                    repository: repository,
                    operations: operations,
                    onCreated: onCreated,
                    onCancelAfterLocalCreate: onCancelAfterLocalCreate
                ),
                close: close
            )
        }
    }
}
