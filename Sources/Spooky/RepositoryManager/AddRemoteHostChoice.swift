import Foundation
import Observation
import SpookyMacAdapters

// MARK: - AddRemoteHostChoice

/// 添加服务器仓库时的 SSH 主机别名选择：从 `~/.ssh/config` 列出可管理的别名，
/// 也支持选 “其他…” 手动输入别名，以及在配置更新后同步候选列表。
@MainActor
@Observable
final class AddRemoteHostChoice {
    /// 菜单里 “其他…” 一项的标记，不会与任何合法主机别名重名。
    static let otherTag = "\u{0}other"

    /// 菜单里 “管理 SSH 主机…” 一项的标记，不会与任何合法主机别名重名。
    static let manageTag = "\u{0}manage"

    /// 从 SSH 配置里读出的可选主机别名，按文件先后并去重。
    private(set) var aliases: [String]

    /// 是否处于 “其他…” 手动输入状态。
    private(set) var usesCustomHost: Bool

    /// 当前选中的或手动输入的主机别名。
    var host: String

    /// 读取的 SSH 配置文件位置。
    @ObservationIgnored
    private let url: URL

    /// 弹出菜单当前对应的标记：手动输入或当前值不在候选里时对应 “其他…”。
    var selectedTag: String {
        usesCustomHost || !aliases.contains(host) ? Self.otherTag : host
    }

    /// 创建主机别名选择状态；配置文件里已有别名时默认选中第一个，没有时展开手动输入。
    ///
    /// - Parameter url: SSH 配置文件的位置；测试传入临时文件。
    init(url: URL = SSHConfigFile.userFile) {
        self.url = url

        let loaded = Self.loadAliases(from: url)
        aliases = loaded
        usesCustomHost = loaded.isEmpty
        host = loaded.first ?? ""
    }

    /// 读取配置文件中的主机别名，按文件先后保留首次出现的名称；读不出时返回空列表。
    ///
    /// - Parameter url: SSH 配置文件的位置。
    static func loadAliases(from url: URL = SSHConfigFile.userFile) -> [String] {
        guard let file = try? SSHConfigFile(contentsOf: url) else {
            return []
        }

        return file.aliases.map(\.alias).reduce(into: []) { result, alias in
            if !result.contains(alias) {
                result.append(alias)
            }
        }
    }

    /// 响应弹出菜单的选择：选 “其他…” 时清空原选项并展开输入框，选候选别名时直接填入。
    ///
    /// - Parameter tag: 菜单项对应的标记。
    func select(_ tag: String) {
        guard tag != Self.manageTag else {
            return
        }

        guard tag != Self.otherTag else {
            if !usesCustomHost {
                usesCustomHost = true
                host = ""
            }

            return
        }

        usesCustomHost = false
        host = tag
    }

    /// 重新读取 SSH 配置并在候选变化时同步当前选择。
    ///
    /// - Returns: 候选列表是否有变化。
    @discardableResult
    func reload() -> Bool {
        let updated = Self.loadAliases(from: url)

        guard updated != aliases else {
            return false
        }

        let hadAliases = !aliases.isEmpty
        aliases = updated

        if usesCustomHost {
            // 原本没有配置任何别名且用户尚未输入时，添加别名后直接选中第一个
            if host.isEmpty, !hadAliases, let first = updated.first {
                usesCustomHost = false
                host = first
            } else if !host.isEmpty, updated.contains(host) {
                // 手动输入的别名已出现在配置中，切回列表选中
                usesCustomHost = false
            }
        } else if !updated.contains(host) {
            // 原先选中的别名已被删掉或改名，改选第一个；已无任何别名时切回手动输入
            if let first = updated.first {
                host = first
            } else {
                usesCustomHost = true
                host = ""
            }
        }

        return true
    }
}
