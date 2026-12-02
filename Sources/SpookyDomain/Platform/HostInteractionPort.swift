import Foundation

// MARK: - SavePanelKind

/// 导出与保存面板的场景类型，由宿主平台据此决定默认扩展名、按钮提示与本地化标题。
package enum SavePanelKind: Sendable, Equatable {
    /// 导出单个文件版本。
    case exportSingleFile(suggestedName: String)

    /// 将版本导出为归档或新目录。
    case exportRevision(suggestedName: String, archive: Bool)

    /// 选择保存补丁文件的目录。
    case savePatchDirectory

    /// 选择导出所选条目的目录。
    case exportEntriesDirectory
}

// MARK: - HostInteractionPort

/// 宿主桌面交互端口：封装打开文件 / 网址、文件管理器定位、剪贴板、提示音与保存 / 选择面板，
/// 避免业务会话与引擎直接耦合 AppKit 或具体窗口系统。
package protocol HostInteractionPort: Sendable {
    /// 播放系统提示音，用于拒绝不可用操作时的即时反馈。
    @MainActor
    func beep()

    /// 将纯文本写入系统剪贴板。
    ///
    /// - Parameter text: 要复制的文本内容。
    @MainActor
    func copyText(_ text: String)

    /// 用系统默认浏览器或处理程序打开网址。
    ///
    /// - Parameter url: 目标网址。
    @MainActor
    func openURL(_ url: URL) async throws

    /// 用指定程序打开本机文件；`application` 为 nil 时交由各文件默认程序打开。
    ///
    /// - Parameters:
    ///   - urls: 本机文件地址列表。
    ///   - application: 指定的本机应用程序地址。
    @MainActor
    func openFiles(_ urls: [URL], withApplication application: URL?) async throws

    /// 在系统文件管理器（Finder）中选中并显示指定文件。
    ///
    /// - Parameter urls: 要显示的文件地址列表。
    @MainActor
    func revealInFileManager(_ urls: [URL])

    /// 弹出保存或选择目录面板，返回用户确认的目标路径；用户取消时返回 nil。
    ///
    /// - Parameter kind: 面板场景与建议名称。
    @MainActor
    func chooseDestination(for kind: SavePanelKind) async -> URL?

    /// 弹出应用程序选择面板，返回用户选中的本机应用地址；用户取消时返回 nil。
    @MainActor
    func chooseApplication() async -> URL?

    /// 查询指定文件名对应的本机默认应用程序地址。
    ///
    /// - Parameter fileName: 文件名或路径。
    @MainActor
    func defaultApplication(forFileName fileName: String) -> URL?

    /// 读取指定应用程序包的标识符（如 macOS 的 Bundle Identifier），用于判断是否支持远程编辑协议。
    ///
    /// - Parameter application: 应用程序地址。
    @MainActor
    func applicationIdentifier(at application: URL) -> String?
}

// MARK: - NoopHostInteraction

/// 不触发系统界面与桌面副作用的空实现，供无头核心引擎与单元测试使用。
package struct NoopHostInteraction: HostInteractionPort {
    /// 创建空桌面交互端口。
    package init() { }

    /// 忽略提示音请求。
    @MainActor
    package func beep() { }

    /// 忽略剪贴板写入请求。
    @MainActor
    package func copyText(_: String) { }

    /// 忽略网址打开请求。
    @MainActor
    package func openURL(_: URL) async throws { }

    /// 忽略文件打开请求。
    @MainActor
    package func openFiles(_: [URL], withApplication _: URL?) async throws { }

    /// 忽略文件管理器定位请求。
    @MainActor
    package func revealInFileManager(_: [URL]) { }

    /// 总是返回 nil，模拟用户取消面板。
    @MainActor
    package func chooseDestination(for _: SavePanelKind) async -> URL? { nil }

    /// 总是返回 nil，模拟用户取消选择应用。
    @MainActor
    package func chooseApplication() async -> URL? { nil }

    /// 无默认应用程序。
    @MainActor
    package func defaultApplication(forFileName _: String) -> URL? { nil }

    /// 无应用程序标识符。
    @MainActor
    package func applicationIdentifier(at _: URL) -> String? { nil }
}
