import AppKit
import SpookyDomain
import SwiftUI

// MARK: - AddUserProfileDialog

/// 把仓库当前的提交人身份存成身份档案：姓名、邮箱与签名密钥取自仓库，只填写档案标题。
///
/// 标题为空、与已有档案重名，或姓名与邮箱都与已有档案相同时不能添加，重复或持久化错误原因显示在错误区。
struct AddUserProfileDialog: View {
    /// 添加身份档案对话框的可观察表单状态，负责输入保留与失败后直接重试。
    @MainActor
    @Observable
    final class FormState {
        /// 档案的姓名。
        let name: String

        /// 档案的邮箱。
        let email: String

        /// 档案的签名密钥；为 nil 时档案不带密钥。
        let signingKey: String?

        /// 身份档案状态存储。
        @ObservationIgnored
        let profiles: UserProfilesStore

        /// 档案标题输入。
        var title: String

        /// 最近一次保存失败的错误说明。
        var saveError: String? = nil

        /// 去掉首尾空格后的标题。
        var trimmedTitle: String {
            title.trimmingCharacters(in: .whitespaces)
        }

        /// 要添加的档案：输入的标题与仓库当前的身份。
        var profile: UserProfile {
            UserProfile(title: trimmedTitle, name: name, email: email, signingKey: signingKey)
        }

        /// 要添加的档案与已有档案的重复项。
        var duplicate: UserProfileDuplicate? {
            profiles.duplicate(of: profile)
        }

        /// 对话框错误区文案：优先显示重复原因，否则显示最近一次保存失败原因。
        var errorMessage: String? {
            duplicate?.message ?? saveError
        }

        /// 标题非空且无重复时可提交（上次因持久化异常失败后仍可直接重试）。
        var canSubmit: Bool {
            !trimmedTitle.isEmpty && duplicate == nil
        }

        /// 构造表单状态。
        init(
            title: String = AppLocalization.text("profiles.newProfile"),
            name: String,
            email: String,
            signingKey: String?,
            profiles: UserProfilesStore
        ) {
            self.title = title
            self.name = name
            self.email = email
            self.signingKey = signingKey
            self.profiles = profiles
        }

        /// 追加新档案；失败时保留标题不关闭弹窗并显示真实错误。
        func submit(close: () -> Void) {
            do {
                _ = try profiles.create(profile)
                saveError = nil
                close()
            } catch let error as UserProfileSaveError {
                saveError = error.localizedErrorMessage
            } catch {
                saveError = AppFailure(error: error, opening: false, location: nil, writing: true).message
            }
        }
    }

    /// 表单状态。
    @State
    private var form: FormState

    /// 关闭对话框。
    let close: () -> Void

    /// 对话框骨架里放可见高 24 pt 的标题输入框；重复或持久化失败的原因显示在错误区。
    var body: some View {
        DialogLayout(
            title: AppLocalization.text("profiles.add"),
            message: AppLocalization.text(
                "profiles.add.message",
                form.name,
                form.email,
                form.signingKey.map(UserProfiles.keyDescription) ?? AppLocalization.text("signing.none")
            ),
            submitTitle: AppLocalization.text("profiles.add.submit"),
            error: form.errorMessage,
            canSubmit: form.canSubmit,
            cancel: close,
            submit: { form.submit(close: close) }
        ) {
            HStack(spacing: 8) {
                Text(AppLocalization.text("profiles.title"))

                SettingsTextField(text: $form.title, label: AppLocalization.text("profiles.title"))
            }
            .padding(.leading, 150)
            .padding(.trailing, 20)
            .padding(.vertical, 20)
        }
        .onChange(of: form.title) {
            form.saveError = nil
        }
    }

    /// 创建添加身份档案对话框。
    init(
        name: String,
        email: String,
        signingKey: String?,
        profiles: UserProfilesStore,
        close: @escaping () -> Void
    ) {
        _form = State(
            initialValue: FormState(
                name: name,
                email: email,
                signingKey: signingKey,
                profiles: profiles
            )
        )
        self.close = close
    }
}

// MARK: - UserProfiles

extension UserProfiles {
    /// 在窗口上以 sheet 打开 “Add User Profile”，把当前提交人身份存成新档案。
    ///
    /// - Parameters:
    ///   - name: 当前的 `user.name`。
    ///   - email: 当前的 `user.email`。
    ///   - signingKey: 当前的 `user.signingkey`；为 nil 时档案不带密钥。
    ///   - profiles: 身份档案状态存储。
    ///   - window: 提交区所在的窗口。
    @MainActor
    static func add(
        name: String,
        email: String,
        signingKey: String?,
        profiles: UserProfilesStore,
        in window: NSWindow
    ) {
        DialogWindow.present(on: window.attachedSheet ?? window) { close in
            AddUserProfileDialog(
                name: name,
                email: email,
                signingKey: signingKey,
                profiles: profiles,
                close: close
            )
        }
    }
}
