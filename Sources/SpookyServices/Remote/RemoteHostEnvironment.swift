import Foundation

// MARK: - RemoteHostEnvironment

/// 体检读到的 B 端非交互 shell 环境：主目录、PATH、找到的 Git、可用的废纸篓程序与 GIT_ 变量名。
///
/// 只在内存里交给界面显示修复方向，不写进日志、错误对象或仓库记录；GIT_ 变量只记名字，不记值。
public struct RemoteHostEnvironment: Sendable, Equatable {
    /// SSH 登录用户在 B 上的主目录。
    public let homeDirectory: String

    /// 非交互 shell 的 PATH，按目录拆开，保持原有顺序。
    public let searchPath: [String]

    /// `command -v git` 找到的 Git；PATH 里没有 Git 时为 nil。
    public let gitPath: String?

    /// `git --version` 的输出；体检没有走到这一步时为 nil。
    public internal(set) var gitVersion: String?

    /// 把文件移进废纸篓的程序；B 上没有可用的程序时为 nil。
    public let trash: RemoteTrash?

    /// 非交互环境里设置了、Spooky 又没有清除的 GIT_ 变量名，它们会改变 Git 查找仓库或读取配置的方式。
    public let gitVariables: [String]

    /// 用已知的环境创建，供测试与界面预览使用。
    public init(
        homeDirectory: String,
        searchPath: [String],
        gitPath: String?,
        gitVersion: String? = nil,
        trash: RemoteTrash? = nil,
        gitVariables: [String] = []
    ) {
        self.homeDirectory = homeDirectory
        self.searchPath = searchPath
        self.gitPath = gitPath
        self.gitVersion = gitVersion
        self.trash = trash
        self.gitVariables = gitVariables
    }
}

// MARK: - RemoteTrash

/// B 上把文件移进废纸篓的程序，由连接体检找到。
public enum RemoteTrash: Sendable, Equatable {
    /// macOS 15 起系统自带的 `/usr/bin/trash`：`-v` 写出每一项在废纸篓里的位置，撤销时据此移回。
    case macOS

    /// GLib 的 `gio trash`，按 freedesktop 规范放进 `~/.local/share/Trash`，不报告位置；关联值是程序的绝对路径。
    case gio(String)

    /// trash-cli 的 `trash-put`，同样按 freedesktop 规范放进废纸篓，不报告位置；关联值是程序的绝对路径。
    case trashPut(String)
}
