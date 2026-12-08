import AppKit
import SpookyMacAdapters

// MARK: - DiffGutterElement

/// 每个可操作逻辑行的虚拟按钮；折行与无换行提示不增加重复按钮。
final class DiffGutterElement: NSAccessibilityElement {
    /// 动作与坐标的所有者。
    private weak var owner: DiffGutterView?

    /// 原始补丁行标识。
    private let lineID: Int

    /// 创建带现有本地化标签的行号按钮。
    init(owner: DiffGutterView, line: DiffLine) {
        self.owner = owner
        lineID = line.id
        super.init()

        setAccessibilityParent(owner)
        setAccessibilityRole(.button)
        setAccessibilityLabel(AppLocalization.text("working.selectLine", line.oldNumber ?? line.newNumber ?? 0))
    }

    /// 按下走鼠标和键盘同一入口。
    override func accessibilityPerformPress() -> Bool {
        // 辅助功能的回调都在主线程上进来；闭包只带走行号栏与行号，下同
        let (owner, lineID) = (owner, lineID)

        return MainActor.assumeIsolated {
            owner?.select(lineID) ?? false
        }
    }

    /// 加载或写入期间按钮仍可读，但不能改变选择。
    override func isAccessibilityEnabled() -> Bool {
        let owner = owner

        return MainActor.assumeIsolated {
            owner?.enabled ?? false
        }
    }

    /// 选择状态由行号栏持有。
    override func accessibilityValue() -> Any? {
        let (owner, lineID) = (owner, lineID)

        let selected = MainActor.assumeIsolated {
            owner?.selected.contains(lineID) ?? false
        }

        return selected ? AppLocalization.text("working.selected") : ""
    }

    /// 虚拟按钮的屏幕范围涵盖该逻辑行的全部折行。
    override func accessibilityFrame() -> NSRect {
        let (owner, lineID) = (owner, lineID)

        return MainActor.assumeIsolated {
            guard let owner, let window = owner.window else { return .zero }

            return window.convertToScreen(owner.convert(owner.frame(for: lineID), to: nil))
        }
    }

    /// VoiceOver 聚焦只移动焦点，不改变正文或行号选区。
    override func setAccessibilityFocused(_ focused: Bool) {
        let (owner, lineID) = (owner, lineID)

        MainActor.assumeIsolated {
            guard focused, let owner, owner.enabled else { return }

            owner.window?.makeFirstResponder(owner)
            owner.focus(lineID)
        }
    }

    /// 键盘焦点与辅助功能焦点使用同一逻辑行。
    override func isAccessibilityFocused() -> Bool {
        let (owner, lineID) = (owner, lineID)

        return MainActor.assumeIsolated {
            owner?.focusedID == lineID && owner?.window?.firstResponder === owner
        }
    }
}

// MARK: - DiffGroupActionElement

/// 两栏里改动组图标的虚拟按钮：标签与悬停提示相同，按下即写入这一组。
final class DiffGroupActionElement: NSAccessibilityElement {
    /// 动作与坐标的所有者。
    private weak var owner: DiffGutterView?

    /// 所在的组，是 `DiffTextContent.segments` 的下标。
    let group: Int

    /// 创建一个改动组图标的按钮。
    init(owner: DiffGutterView, group: Int) {
        self.owner = owner
        self.group = group
        super.init()

        setAccessibilityParent(owner)
        setAccessibilityRole(.button)
    }

    /// 文案随行选择变化：组里有选中的行时按行数取行的文案。
    override func accessibilityLabel() -> String? {
        let (owner, group) = (owner, group)

        return MainActor.assumeIsolated {
            owner?.actionTitle(group: group)
        }
    }

    /// 按下与点按图标走同一入口。
    override func accessibilityPerformPress() -> Bool {
        let (owner, group) = (owner, group)

        return MainActor.assumeIsolated {
            owner?.performAction(group: group) ?? false
        }
    }

    /// 加载或写入期间按钮仍可读，但不能写入。
    override func isAccessibilityEnabled() -> Bool {
        let owner = owner

        return MainActor.assumeIsolated {
            owner?.enabled ?? false
        }
    }

    /// 按钮的屏幕范围是图标在行号栏里的区域。
    override func accessibilityFrame() -> NSRect {
        let (owner, group) = (owner, group)

        return MainActor.assumeIsolated {
            guard
                let owner,
                let window = owner.window,
                let icon = owner.actionIcons().first(where: { $0.group == group })
            else {
                return .zero
            }

            return window.convertToScreen(owner.convert(icon.rect, to: nil))
        }
    }
}
