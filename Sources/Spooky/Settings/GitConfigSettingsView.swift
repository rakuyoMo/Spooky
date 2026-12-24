import SpookyMacAdapters
import SwiftUI

// MARK: - GitConfigSettingsView

/// Git Config 页：本机使用的 Git 程序、本机全局配置里的提交人身份、提交签名，以及外部比较、合并工具，组间以分隔线隔开；修改立即生效。
struct GitConfigSettingsView: View {
    /// 本机 Git 程序的选择与全局配置使用同一运行环境。
    let preferences: LocalExecutionPreferences

    /// 应用级身份档案状态存储。
    let profiles: UserProfilesStore

    /// 全局配置的读写状态。
    @State
    private var model: GlobalGitConfigModel

    /// 标签右对齐、控件列宽 310 pt 的表单，读写失败时在底部说明。
    var body: some View {
        SettingsForm(layout: .gitConfig) {
            GitProgramSettingsRow(preferences: preferences)

            SettingsSeparator()

            GitIdentityRows(model: model, profiles: profiles)

            SettingsSeparator()

            GitSigningRows(model: model)

            SettingsSeparator()

            ExternalToolSettingsRows()

            // 说明与分隔线左右对齐
            if let failure = model.failure {
                SettingsFailureView(title: failure.title, details: failure.details, isOutput: true)
                    .padding(.top, 16)
                    .padding(.horizontal, SettingsFormLayout.separatorInset)
            }
        }
        .task {
            await model.reload()
            await model.reloadKeys()
        }
    }

    /// 创建与应用执行环境相连的配置页。
    init(engine: SpookyEngine) {
        preferences = engine.executionPreferences
        profiles = engine.userProfiles
        _model = State(initialValue: GlobalGitConfigModel(transport: engine.transport))
    }
}

// MARK: - GlobalGitConfigModel.Failure + Presentation

extension GlobalGitConfigModel.Failure {
    /// 读取或写入失败的本地化标题。
    var title: String {
        switch operation {
        case .read: AppLocalization.text("gitConfig.error.read")
        case .write: AppLocalization.text("gitConfig.error.write")
        }
    }

    /// Git 的原始输出与退出码，可选中复制。
    var details: String {
        FailureLocalizer.localize(core).details
    }
}
