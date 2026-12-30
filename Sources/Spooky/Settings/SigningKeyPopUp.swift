import AppKit
import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - SigningKeyPopUp

/// 签名密钥的弹出菜单：本机的密钥、本机找不到的已配置密钥、不带密钥，以及分隔线后的 “新建 GPG 密钥…” 动作项；
/// 身份档案、Git Config 页与仓库设置共用。
///
/// 找不到的已配置密钥只用来显示当前的配置，不是可以换用的密钥，所以不可选。带提示时，密钥的菜单项提示它的完整写法，
/// 找不到的已配置密钥提示配置的值，弹出按钮提示选中的一项。底部动作项不可用时置灰，并始终保留说明原因的提示。
struct SigningKeyPopUp: NSViewRepresentable {
    /// 菜单底部 “新建 GPG 密钥…” 动作项的可用状态与点击回调。
    struct CreateAction {
        /// 本机 GPG 探测状态；为 `.available` 时动作项可点击，其余状态置灰并显示原因提示。
        let availability: LocalGPGAvailability

        /// 点击启用态动作项并在菜单淡出后触发的回调。
        let perform: @MainActor () -> Void
    }

    /// 本机的签名密钥。
    let keys: [SigningKey]

    /// 本机找不到的已配置密钥；没有时为 nil。
    let unknown: String?

    /// 选中的值：密钥写入配置的值、找不到的已配置密钥，或表示不带密钥的 nil。
    @Binding
    var selection: String?

    /// 是否给密钥菜单项与弹出按钮加提示。
    var showsToolTips = true

    /// 底部 “新建 GPG 密钥…” 动作项配置；为 nil 时不展示该动作项。
    var createAction: CreateAction? = nil

    /// 选择动作的目标。
    func makeCoordinator() -> Coordinator {
        Coordinator()
    }

    /// 系统样式的弹出按钮，菜单项的可用性由各项自己决定。
    func makeNSView(context: Context) -> NSPopUpButton {
        let button = NSPopUpButton(frame: .zero, pullsDown: false)
        button.autoenablesItems = false
        button.menu?.autoenablesItems = false
        button.target = context.coordinator
        button.action = #selector(Coordinator.choose(_:))

        return button
    }

    /// 各项变了才重建菜单，再选中选中的值，弹出按钮的提示随之更换；外面禁用时按钮随之不可用。
    func updateNSView(_ button: NSPopUpButton, context: Context) {
        let entries = Self.entries(
            keys: keys,
            unknown: unknown,
            showsToolTips: showsToolTips,
            gpgAvailability: createAction?.availability
        )

        button.isEnabled = context.environment.isEnabled

        Self.synchronize(
            button: button,
            coordinator: context.coordinator,
            entries: entries,
            selection: $selection,
            onCreateGPGKey: createAction?.perform
        )
    }

    /// 宽度取提议的宽度，没有提议时按菜单里最宽的一项；高度是弹出按钮自己的高度。
    func sizeThatFits(_ proposal: ProposedViewSize, nsView button: NSPopUpButton, context _: Context) -> CGSize? {
        let intrinsic = button.intrinsicContentSize
        return CGSize(width: proposal.width ?? intrinsic.width, height: intrinsic.height)
    }
}

// MARK: - Entries

extension SigningKeyPopUp {
    /// 与 `NSMenu.items` 严格一一对应的菜单条目。
    enum Entry: Equatable {
        /// 本机可用的签名密钥。
        case key(title: String, value: String, toolTip: String?)

        /// 本机找不到的已配置密钥（仅展示，不可选）。
        case unknown(title: String, value: String, toolTip: String?)

        /// 不带签名密钥。
        case none(title: String)

        /// 分隔线。
        case separator

        /// 底部 “新建 GPG 密钥…” 动作项。
        case createGPGKey(title: String, isEnabled: Bool, toolTip: String?)

        /// 判断该条目是否对应当前选中的配置值。
        func matchesSelection(_ selection: String?) -> Bool {
            switch self {
            case .key(_, let value, _), .unknown(_, let value, _):
                selection == value

            case .none:
                selection == nil

            case .separator, .createGPGKey:
                false
            }
        }

        /// 选中该条目时显示在弹出按钮上的提示。
        var buttonToolTip: String? {
            switch self {
            case .key(_, _, let toolTip), .unknown(_, _, let toolTip):
                toolTip

            case .none, .separator, .createGPGKey:
                nil
            }
        }
    }

    /// 生成与 `NSMenu.items` 严格 1:1 对应的菜单条目列表。
    ///
    /// - Parameters:
    ///   - keys: 本机的签名密钥。
    ///   - unknown: 本机找不到的已配置密钥。
    ///   - showsToolTips: 是否给密钥条目加提示；置灰的 “新建 GPG 密钥…” 动作项始终带提示。
    ///   - gpgAvailability: 本机 GPG 可用性；为 nil 时不追加分隔线与新建项。
    static func entries(
        keys: [SigningKey],
        unknown: String?,
        showsToolTips: Bool,
        gpgAvailability: LocalGPGAvailability? = nil
    ) -> [Entry] {
        var result: [Entry] = keys.map { key in
            .key(
                title: UserProfiles.title(of: key),
                value: key.value,
                toolTip: showsToolTips ? (key.publicKeyLine ?? key.value) : nil
            )
        }

        if let unknown {
            result.append(
                .unknown(
                    title: UserProfiles.unknownKeyTitle(unknown),
                    value: unknown,
                    toolTip: showsToolTips ? unknown : nil
                )
            )
        }

        result.append(.none(title: AppLocalization.text("signing.none")))

        if let gpgAvailability {
            result.append(.separator)
            result.append(
                .createGPGKey(
                    title: AppLocalization.text("signing.createGPGKey.menu"),
                    isEnabled: gpgAvailability.isAvailable,
                    toolTip: Self.createGPGKeyToolTip(for: gpgAvailability)
                )
            )
        }

        return result
    }

    /// 根据本机 GPG 探测状态生成 “新建 GPG 密钥…” 置灰时的工具提示；可用时为 nil。
    ///
    /// - Parameter availability: 本机 GPG 可用性。
    static func createGPGKeyToolTip(for availability: LocalGPGAvailability) -> String? {
        let minimum = GnuPGVersion.minimum.description

        switch availability {
        case .available:
            return nil

        case .notFound:
            return AppLocalization.text("signing.createGPGKey.unavailable.notFound", minimum)

        case .invalidConfiguredProgram(let program):
            return AppLocalization.text(
                "signing.createGPGKey.unavailable.invalidProgram",
                HomePath.abbreviated(program),
                minimum
            )

        case .outdated(let program, let version):
            return AppLocalization.text(
                "signing.createGPGKey.unavailable.outdated",
                HomePath.abbreviated(program),
                version.description,
                minimum
            )
        }
    }

    /// 将条目列表、选中值与动作回调同步到 `NSPopUpButton` 及其协调器。
    @MainActor
    static func synchronize(
        button: NSPopUpButton,
        coordinator: Coordinator,
        entries: [Entry],
        selection: Binding<String?>,
        onCreateGPGKey: (@MainActor () -> Void)?
    ) {
        coordinator.selection = selection
        coordinator.onCreateGPGKey = onCreateGPGKey

        if coordinator.entries != entries {
            coordinator.entries = entries
            button.removeAllItems()
            button.menu?.autoenablesItems = false

            for entry in entries {
                button.menu?.addItem(makeMenuItem(for: entry))
            }

            button.invalidateIntrinsicContentSize()
        }

        coordinator.restoreSelection(on: button)
    }

    /// 为单条菜单条目构造对应的 `NSMenuItem`。
    @MainActor
    private static func makeMenuItem(for entry: Entry) -> NSMenuItem {
        switch entry {
        case .key(let title, _, let toolTip):
            let item = NSMenuItem(title: title, action: nil, keyEquivalent: "")
            item.toolTip = toolTip
            item.isEnabled = true
            return item

        case .unknown(let title, _, let toolTip):
            let item = NSMenuItem(title: title, action: nil, keyEquivalent: "")
            item.toolTip = toolTip
            item.isEnabled = false
            return item

        case .none(let title):
            let item = NSMenuItem(title: title, action: nil, keyEquivalent: "")
            item.isEnabled = true
            return item

        case .separator:
            return NSMenuItem.separator()

        case .createGPGKey(let title, let isEnabled, let toolTip):
            let item = NSMenuItem(title: title, action: nil, keyEquivalent: "")
            item.toolTip = toolTip
            item.isEnabled = isEnabled
            return item
        }
    }
}

// MARK: SigningKeyPopUp.Coordinator

extension SigningKeyPopUp {
    /// 弹出按钮选择动作的目标。
    @MainActor
    final class Coordinator: NSObject {
        /// 菜单现在的各项，与 `NSMenu.items` 一一对应。
        var entries: [Entry] = []

        /// 选中的值。
        var selection = Binding<String?>.constant(nil)

        /// 点击启用态 “新建 GPG 密钥…” 时的动作回调。
        var onCreateGPGKey: (@MainActor () -> Void)?

        /// 将弹出按钮的选中索引与按钮提示恢复至当前 `selection` 对应的条目。
        func restoreSelection(on button: NSPopUpButton) {
            let index = entries.firstIndex { $0.matchesSelection(selection.wrappedValue) }

            button.selectItem(at: index ?? -1)
            button.toolTip = index.flatMap { entries[$0].buttonToolTip }
        }

        /// 处理菜单项点击：密钥与 “不带密钥” 更新选中值，动作项立即复原原选区再延后回调。
        @objc
        func choose(_ sender: NSPopUpButton) {
            let index = sender.indexOfSelectedItem

            guard entries.indices.contains(index) else {
                return
            }

            switch entries[index] {
            case .key(_, let value, let toolTip):
                selection.wrappedValue = value
                sender.toolTip = toolTip

            case .none:
                selection.wrappedValue = nil
                sender.toolTip = nil

            case .unknown, .separator:
                restoreSelection(on: sender)

            case .createGPGKey(_, let isEnabled, _):
                // 动作项不对应任何配置值，立即恢复弹出按钮的选中项与提示再在菜单淡出后触发。
                restoreSelection(on: sender)

                guard isEnabled, let action = onCreateGPGKey else {
                    return
                }

                MenuAction.afterDismissal(action)
            }
        }
    }
}
