import SwiftUI

// MARK: - SettingsPage

/// 设置窗口的一页：页签名、页签图标与内容视图。
///
/// 页签按 ``all`` 的顺序排列；加一页只需定义它并把它放进 ``all``。
@MainActor
struct SettingsPage {

    /// 页签名的资源键，也是这一页在页签控制器里的标识。
    let key: String

    /// 页签图标的符号名，系统符号或 `AppSymbol` 里的自绘图形。
    let symbol: String

    /// 生成这一页的内容视图。
    let content: (SpookyEngine) -> AnyView
}

// MARK: - Pages

extension SettingsPage {

    /// 页签的顺序。
    static let all: [SettingsPage] = [
        .general,
        .appearance,
        .gitConfig,
        .text,
        .editor,
        .themes,
        .accounts,
        .sshHosts,
        .integration,
        .toolbar,
        .environment,
        .updates,
    ]

    /// 克隆目录、终端、自动获取、历史、工作区列表与窗口恢复等通用设置。
    static let general = SettingsPage(key: "settings.general", symbol: "gearshape") { engine in
        AnyView(GeneralSettingsView(settings: engine.settings))
    }

    /// App 的浅色、深色或跟随系统外观。
    static let appearance = SettingsPage(key: "settings.appearance", symbol: "paintpalette") { _ in
        AnyView(AppearanceSettingsView())
    }

    /// 本机全局 Git 配置里的提交人身份与提交签名。
    static let gitConfig = SettingsPage(key: "settings.gitConfig", symbol: AppSymbol.branch) { engine in
        AnyView(GitConfigSettingsView(engine: engine))
    }

    /// Diff 视图、语法着色、不可见字符与 Tab 宽度。
    static let text = SettingsPage(key: "settings.text", symbol: "note.text") { _ in
        AnyView(TextSettingsView())
    }

    /// 提交信息编辑器的字数、折行与注释行。
    static let editor = SettingsPage(key: "settings.editor", symbol: "square.and.pencil") { _ in
        AnyView(EditorSettingsView())
    }

    /// 文本区主题。
    static let themes = SettingsPage(key: "settings.themes", symbol: "paintbrush") { engine in
        AnyView(ThemesSettingsView(store: engine.themes))
    }

    /// 提交时使用的身份档案与托管账号。
    static let accounts = SettingsPage(key: "settings.accounts", symbol: "person.crop.circle") { engine in
        AnyView(
            VStack(alignment: .leading, spacing: 20) {
                UserProfilesSettingsView(hosts: engine.hosts, profiles: engine.userProfiles)

                AccountsSettingsView(accountEngine: engine.accountEngine)
            }
            .padding(.horizontal, SettingsFormLayout.horizontalMargin)
            .padding(.vertical, SettingsFormLayout.verticalMargin)
            .frame(width: SettingsFormLayout.windowWidth)
        )
    }

    /// `~/.ssh/config` 里的主机别名。
    static let sshHosts = SettingsPage(key: "settings.sshHosts", symbol: "server.rack") { engine in
        AnyView(SSHHostsSettingsView(persistence: engine.persistence, bookmarks: engine.bookmarks))
    }

    /// github.com 链接、SSH agent 与崩溃报告等与外部服务和工具的集成。
    static let integration = SettingsPage(key: "settings.integration", symbol: "gearshape.2") { engine in
        AnyView(IntegrationSettingsView(preferences: engine.executionPreferences))
    }

    /// 在仓库窗口工具栏里运行脚本的自定义按钮。
    static let toolbar = SettingsPage(key: "settings.toolbar", symbol: "macwindow") { engine in
        AnyView(ToolbarSettingsView(store: engine.toolbarButtons))
    }

    /// 本机执行 Git 时附加的环境变量。
    static let environment = SettingsPage(key: "settings.environment", symbol: "apple.terminal") { engine in
        AnyView(EnvironmentSettingsView(
            preferences: engine.executionPreferences,
            bookmarks: engine.bookmarks,
            hosts: engine.hosts
        ))
    }

    /// 更新通道、自动检查与下载、检查间隔与最近一次检查。
    static let updates = SettingsPage(key: "settings.updates", symbol: "arrow.down.circle") { _ in
        AnyView(UpdatesSettingsView())
    }
}
