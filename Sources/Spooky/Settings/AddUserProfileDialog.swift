import AppKit
import SpookyDomain
import SwiftUI

// MARK: - AddUserProfileDialog

/// 把仓库当前的提交人身份存成身份档案：姓名、邮箱与签名密钥取自仓库，只填写档案标题。
///
/// 标题为空、与已有档案重名，或姓名与邮箱都与已有档案相同时不能添加，重复的原因显示在错误区。
struct AddUserProfileDialog: View {
    /// 档案的姓名。
    let name: String

    /// 档案的邮箱。
    let email: String

    /// 档案的签名密钥；为 nil 时档案不带密钥。
    let signingKey: String?

    /// 身份档案状态存储。
    let profiles: UserProfilesStore

    /// 关闭对话框。
    let close: () -> Void

    /// 档案标题。
    @State
    private var title = AppLocalization.text("profiles.newProfile")

    /// 对话框骨架里放可见高 24 pt 的标题输入框；重复的原因显示在错误区。
    var body: some View {
        DialogLayout(
            title: AppLocalization.text("profiles.add"),
            message: AppLocalization.text(
                "profiles.add.message",
                name,
                email,
                signingKey.map(UserProfiles.keyDescription) ?? AppLocalization.text("signing.none")
            ),
            submitTitle: AppLocalization.text("profiles.add.submit"),
            error: duplicate?.message,
            canSubmit: !trimmedTitle.isEmpty && duplicate == nil,
            cancel: close,
            submit: add
        ) {
            HStack(spacing: 8) {
                Text(AppLocalization.text("profiles.title"))

                SettingsTextField(text: $title, label: AppLocalization.text("profiles.title"))
            }
            .padding(.leading, 150)
            .padding(.trailing, 20)
            .padding(.vertical, 20)
        }
    }
}

// MARK: - Private

extension AddUserProfileDialog {
    /// 去掉首尾空格后的标题。
    private var trimmedTitle: String {
        title.trimmingCharacters(in: .whitespaces)
    }

    /// 要添加的档案与已有档案的重复。
    private var duplicate: UserProfileDuplicate? {
        profiles.duplicate(of: profile)
    }

    /// 要添加的档案：输入的标题与仓库当前的身份。
    private var profile: UserProfile {
        UserProfile(title: trimmedTitle, name: name, email: email, signingKey: signingKey)
    }

    /// 追加新档案，已有档案原样保留。
    private func add() {
        guard (try? profiles.save(profile)) != nil else {
            return
        }

        close()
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
