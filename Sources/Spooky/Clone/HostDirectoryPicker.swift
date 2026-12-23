import AppKit
import Observation
import SpookyMacAdapters
import SwiftUI

// MARK: - HostDirectoryChoice

/// 对话框里选择目标机器与目录的状态模型：在本机、书签中已知服务器或手动输入的主机之间切换。
///
/// 切换到已知服务器时不缓存旧目录，先清空路径并异步读取服务器用户主目录。
@MainActor
@Observable
final class HostDirectoryChoice {
    /// 菜单中 “This Mac” 选项的标记，使用空字符前缀避免与主机别名冲突。
    static let localTag = "\u{0}local"

    /// 菜单中 “Other Server…” 选项的标记，使用空字符前缀避免与主机别名冲突。
    static let otherTag = "\u{0}other"

    /// 菜单里列出的已知服务器主机别名。
    let hosts: [String]

    /// 切回本机时使用的默认目录路径。
    let localDefaultPath: String

    /// 是否选了 “Other Server…” 以手动输入主机别名。
    private(set) var usesOtherHost: Bool

    /// 当前选中的目标目录（本机或某台服务器上的绝对路径）。
    private(set) var directory: RepositoryLocation

    /// 是否正在弹出远端目录浏览面板。
    var isBrowsing = false

    /// 读取服务器主目录的服务入口。
    @ObservationIgnored
    private let hostEngine: HostEngine

    /// 切换已知服务器时异步获取远端用户主目录的任务。
    @ObservationIgnored
    private var homeTask: Task<Void, Never>? = nil

    /// 机器弹出菜单当前应选中的标记：本机返回 `localTag`，手填或未知主机返回 `otherTag`，其余返回主机别名。
    var selectedTag: String {
        guard let host = directory.host else {
            return Self.localTag
        }

        return usesOtherHost || !hosts.contains(host) ? Self.otherTag : host
    }

    /// 创建目标机器与目录选择状态。
    ///
    /// - Parameters:
    ///   - directory: 初始目标位置。
    ///   - localDefaultPath: 切回本机时恢复的默认目录路径。
    ///   - hosts: 下拉菜单列出的服务器主机别名。
    ///   - hostEngine: 用于读取远端主目录的主机服务。
    init(
        directory: RepositoryLocation,
        localDefaultPath: String,
        hosts: [String],
        hostEngine: HostEngine = HostEngine()
    ) {
        self.directory = directory
        self.localDefaultPath = localDefaultPath
        self.hosts = hosts
        self.hostEngine = hostEngine

        if let host = directory.host {
            usesOtherHost = host.isEmpty || !hosts.contains(host)
        } else {
            usesOtherHost = false
        }
    }

    /// 从书签中提取去重且按本地化标准顺序升序排列的服务器主机别名列表。
    ///
    /// - Parameter bookmarks: 仓库书签存储。
    static func knownHosts(in bookmarks: RepositoryBookmarks) -> [String] {
        Set(bookmarks.repositories.compactMap(\.location?.host))
            .sorted { $0.localizedStandardCompare($1) == .orderedAscending }
    }

    /// 切换目标机器并按机器类型重置目录状态。
    ///
    /// - Parameter tag: 机器弹出菜单选中的标记或主机别名。
    func selectMachine(_ tag: String) {
        homeTask?.cancel()
        homeTask = nil

        switch tag {
        case Self.localTag:
            usesOtherHost = false
            directory = .local(path: localDefaultPath)

        case Self.otherTag:
            usesOtherHost = true
            directory = .remote(host: "", path: "")

        default:
            usesOtherHost = false
            directory = .remote(host: tag, path: "")

            let engine = hostEngine

            homeTask = Task { [weak self] in
                let environment = try? await engine.environment(on: tag)

                // 等待读取主目录期间用户可能已经切换机器或手填路径
                guard
                    !Task.isCancelled,
                    let self,
                    directory == .remote(host: tag, path: ""),
                    let home = environment?.homeDirectory
                else {
                    return
                }

                directory = .remote(host: tag, path: home)
            }
        }
    }

    /// 更新手动输入的主机别名，并在别名变更时清空路径与未完成的主目录任务。
    ///
    /// - Parameter host: 输入的主机别名。
    func setCustomHost(_ host: String) {
        guard directory.host != host else {
            return
        }

        homeTask?.cancel()
        homeTask = nil
        directory = .remote(host: host, path: "")
    }

    /// 更新当前服务器的目标路径，并取消未完成的主目录读取任务。
    ///
    /// - Parameter path: 服务器上的目标目录路径。
    func setRemotePath(_ path: String) {
        guard let host = directory.host else {
            return
        }

        homeTask?.cancel()
        homeTask = nil
        directory = .remote(host: host, path: path)
    }

    /// 更新本机目标路径，并关闭手动输入主机状态。
    ///
    /// - Parameter path: 本机目标目录路径。
    func setLocalPath(_ path: String) {
        homeTask?.cancel()
        homeTask = nil
        usesOtherHost = false
        directory = .local(path: path)
    }

    /// 取消未完成的远端主目录读取任务。
    func cancelTasks() {
        homeTask?.cancel()
        homeTask = nil
    }
}

// MARK: - HostDirectoryRows

/// 展平的目标机器与目录表单行：直接返回 `DialogFormRow` 序列，避免中间 `View` 包装与嵌套 `@State` 影响首次切换刷新。
@MainActor
enum HostDirectoryRows {
    /// 生成目标机器、条件性主机别名输入与目录选择表单行。
    ///
    /// - Parameters:
    ///   - label: 目标机器一行的标签文字。
    ///   - choice: 机器与目录选择状态。
    ///   - onMachineChange: 菜单切换机器后的附加回调。
    @ViewBuilder
    static func rows(
        label: String,
        choice: HostDirectoryChoice,
        onMachineChange: (() -> Void)? = nil
    ) -> some View {
        DialogFormRow(label: label) {
            HostDirectoryPopUp(
                items: machineItems(for: choice),
                selectedTag: choice.selectedTag,
                accessibilityLabel: label
            ) { tag in
                // 主机别名行与挂载行同时出现或收起时，由外层动画事务同步驱动对话框高度变化
                DialogAnimation.perform {
                    choice.selectMachine(tag)
                    onMachineChange?()
                }
            }
        }

        if choice.usesOtherHost {
            DialogFormRow(label: AppLocalization.text("remote.host")) {
                TextField(
                    "",
                    text: customHostBinding(for: choice),
                    prompt: Text(AppLocalization.text("remote.host.placeholder"))
                )
                .accessibilityIdentifier("destination-host")
            }
        }

        DialogFormRow(label: AppLocalization.text("clone.directory")) {
            if let host = choice.directory.host {
                HStack(spacing: 8) {
                    TextField(
                        "",
                        text: remotePathBinding(for: choice),
                        prompt: Text(AppLocalization.text("clone.directory.prompt"))
                    )
                    .accessibilityIdentifier("destination-path")

                    Button(AppLocalization.text("clone.browse")) {
                        choice.isBrowsing = true
                    }
                    .disabled(host.isEmpty)
                }
            } else {
                HStack(spacing: 8) {
                    Text(choice.directory.path)
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)

                    Button(AppLocalization.text("bookmarks.create.choose")) {
                        chooseLocalDirectory(choice: choice)
                    }
                }
            }
        }
    }
}

// MARK: - HostDirectoryPopUp

/// 目标机器选择弹出按钮：使用原生 `NSPopUpButton` 在本机、书签中已知服务器与 “其他服务器…” 之间切换，
/// 确保模态对话框中的首次选择同步立即生效。
private struct HostDirectoryPopUp: NSViewRepresentable {
    /// 菜单项模型，区分可选项与分隔线。
    enum Item: Equatable {
        /// 普通可选项，携带显示标题与选择标记。
        case option(title: String, tag: String)

        /// 菜单分隔线。
        case separator
    }

    /// 菜单项列表。
    let items: [Item]

    /// 当前选中的选择标记。
    let selectedTag: String

    /// 辅助功能标签文字。
    let accessibilityLabel: String

    /// 选中某一项后的回调。
    let select: (String) -> Void

    /// 创建弹出按钮动作协调器。
    func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    /// 创建系统样式的 `NSPopUpButton`，内容过长时在中间截断。
    func makeNSView(context: Context) -> NSPopUpButton {
        let button = NSPopUpButton(frame: .zero, pullsDown: false)
        button.autoenablesItems = false
        button.cell?.lineBreakMode = .byTruncatingMiddle
        button.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        button.target = context.coordinator
        button.action = #selector(Coordinator.choose(_:))
        button.setAccessibilityLabel(accessibilityLabel)

        return button
    }

    /// 菜单项变化时重建菜单并同步选中项，表单禁用时按钮随之禁用。
    func updateNSView(_ button: NSPopUpButton, context: Context) {
        let coordinator = context.coordinator
        coordinator.select = select
        button.isEnabled = context.environment.isEnabled

        if coordinator.items != items {
            coordinator.items = items
            button.removeAllItems()

            for item in items {
                switch item {
                case .option(let title, _):
                    let menuItem = NSMenuItem(title: title, action: nil, keyEquivalent: "")
                    button.menu?.addItem(menuItem)

                case .separator:
                    button.menu?.addItem(.separator())
                }
            }

            button.invalidateIntrinsicContentSize()
        }

        let index = items.firstIndex {
            if case .option(_, let tag) = $0 { tag == selectedTag } else { false }
        }

        button.selectItem(at: index ?? 0)
    }

    /// 宽度不超过提议宽度，放不下时由按钮截断标题，高度沿用按钮固有高度。
    func sizeThatFits(_ proposal: ProposedViewSize, nsView button: NSPopUpButton, context _: Context) -> CGSize? {
        let fitting = button.intrinsicContentSize

        guard let width = proposal.width else {
            return fitting
        }

        return CGSize(width: min(fitting.width, width), height: fitting.height)
    }
}

// MARK: HostDirectoryPopUp.Coordinator

extension HostDirectoryPopUp {
    /// 处理 `NSPopUpButton` 选择动作的协调器。
    @MainActor
    final class Coordinator: NSObject {
        /// 菜单项列表，与 `NSPopUpButton` 中的菜单项下标一一对应。
        var items: [Item] = []

        /// 选中可选项后的回调。
        var select: (String) -> Void = { _ in }

        /// 响应菜单选择并回调对应项的选择标记。
        @objc
        func choose(_ sender: NSPopUpButton) {
            let index = sender.indexOfSelectedItem

            guard items.indices.contains(index), case .option(_, let tag) = items[index] else {
                return
            }

            select(tag)
        }
    }
}

// MARK: - Private

extension HostDirectoryRows {
    /// 生成目标机器弹出按钮的菜单项列表：本机、已知服务器别名以及 “其他服务器…”。
    private static func machineItems(for choice: HostDirectoryChoice) -> [HostDirectoryPopUp.Item] {
        var items: [HostDirectoryPopUp.Item] = [
            .option(title: AppLocalization.text("clone.machine.local"), tag: HostDirectoryChoice.localTag),
        ]

        if !choice.hosts.isEmpty {
            items.append(.separator)
            items.append(contentsOf: choice.hosts.map { .option(title: $0, tag: $0) })
        }

        items.append(.separator)
        items.append(.option(title: AppLocalization.text("clone.machine.other"), tag: HostDirectoryChoice.otherTag))

        return items
    }

    /// 手动输入主机别名的绑定。
    private static func customHostBinding(for choice: HostDirectoryChoice) -> Binding<String> {
        Binding(
            get: { choice.directory.host ?? "" },
            set: { choice.setCustomHost($0) }
        )
    }

    /// 远端目录路径的绑定。
    private static func remotePathBinding(for choice: HostDirectoryChoice) -> Binding<String> {
        Binding(
            get: { choice.directory.path },
            set: { choice.setRemotePath($0) }
        )
    }

    /// 以 sheet 弹出本机目录选择面板，支持新建目录。
    private static func chooseLocalDirectory(choice: HostDirectoryChoice) {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        panel.canCreateDirectories = true
        panel.directoryURL = URL(fileURLWithPath: choice.directory.path)
        panel.prompt = AppLocalization.text("bookmarks.create.choosePrompt")

        // 应用级模态对话框里优先挂在模态窗口上，避免附到下层窗口
        guard let window = NSApp.modalWindow ?? NSApp.keyWindow else {
            return
        }

        panel.beginSheetModal(for: window) { response in
            if response == .OK, let url = panel.url {
                choice.setLocalPath(url.path)
            }
        }
    }
}
