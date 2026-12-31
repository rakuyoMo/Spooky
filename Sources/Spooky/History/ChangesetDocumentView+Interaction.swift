import AppKit
import SpookyDomain
import SwiftUI

// MARK: - Focus & Keyboard Navigation

extension ChangesetDocumentView {
    /// 成为窗口第一响应者时刷新在屏选区高亮配色。
    override func becomeFirstResponder() -> Bool {
        let accepted = super.becomeFirstResponder()

        if accepted {
            isDocumentFocused = true
            refreshMountedRowAppearances()
        }

        return accepted
    }

    /// 交出窗口第一响应者时刷新在屏选区高亮配色。
    override func resignFirstResponder() -> Bool {
        let accepted = super.resignFirstResponder()

        if accepted {
            isDocumentFocused = false
            refreshMountedRowAppearances()
        }

        return accepted
    }

    /// 处理方向键 `↑` / `↓` 与 `⇧↑` / `⇧↓` 选区移动与最小滚动；其余按键透传默认响应链。
    override func keyDown(with event: NSEvent) {
        guard
            let configuration,
            !configuration.files.isEmpty,
            event.keyCode == 125 || event.keyCode == 126,
            event.modifierFlags.isDisjoint(with: [.command, .option, .control])
        else {
            super.keyDown(with: event)

            return
        }

        let movingDown = event.keyCode == 125
        let extending = event.modifierFlags.contains(.shift)
        let order = configuration.files.map(\.path)

        var updatedSelection = configuration.selection
        updatedSelection.move(
            by: movingDown ? 1 : -1,
            extending: extending,
            order: order
        )

        let visibleRect = currentVisibleRect()
        let visibleHeaders = ChangesetScrollAnchor.visibleHeaderPaths(
            frames: slotFrames,
            visibleTop: visibleRect.minY,
            visibleHeight: visibleRect.height,
            headerHeight: Self.rowHeaderHeight
        )

        let target = updatedSelection.scrollTarget(
            movingDown: movingDown,
            visible: visibleHeaders,
            expanded: configuration.expandedPaths
        )

        configuration.onSelectionChange(updatedSelection)

        if let target {
            scrollRowToVisible(path: target.path, alignsTop: target.alignsTop)
        }
    }

    /// 用户主动点选文件行时更新选区并将键盘焦点移交给当前文档视图。
    ///
    /// - Parameter path: 被点击的文件路径。
    func handleUserRowClick(path: String) {
        guard let configuration else {
            return
        }

        let modifiers = NSEvent.modifierFlags
        var updatedSelection = configuration.selection
        updatedSelection.click(
            path,
            extending: modifiers.contains(.shift),
            toggling: modifiers.contains(.command),
            order: configuration.files.map(\.path)
        )

        configuration.onSelectionChange(updatedSelection)

        if window?.firstResponder !== self {
            _ = window?.makeFirstResponder(self)
        }
    }

    /// 记录用户主动点击披露三角展开 / 收起的行，供当前帧滚动锚点避免反向跳动。
    ///
    /// - Parameter path: 被点击切换展开状态的文件路径。
    func noteExplicitToggle(path: String) {
        activeUserTogglePath = path
    }

    /// 窗口 key 状态变化时刷新已挂载行的选区高亮色。
    @objc
    func handleWindowKeyStateChanged(_: Notification) {
        isDocumentFocused = window?.firstResponder === self
        refreshMountedRowAppearances()
    }

    /// 将当前已挂载文件行的选中底色与前景强调色与窗口 / 焦点状态同步。
    func refreshMountedRowAppearances() {
        guard let configuration else {
            return
        }

        let width = lastLaidOutWidth > 0 ? lastLaidOutWidth : currentViewportWidth()

        guard width > 0 else {
            return
        }

        let style = currentSelectionStyle()

        for (path, host) in rowHosts {
            guard let file = fileByPath[path] else {
                continue
            }

            let selected = configuration.selection.paths.contains(path)
            updateRowHost(
                host,
                file: file,
                selectionColor: selected ? style.color : nil,
                emphasized: style.emphasized,
                configuration: configuration,
                width: width
            )
        }
    }

    /// 按键盘移动方向将目标文件行精确滚动至视口顶边或底边，并同步完成目标行挂载。
    private func scrollRowToVisible(path: String, alignsTop: Bool) {
        guard
            let scrollView = enclosingScrollView,
            let slot = slotFrames.first(where: { $0.id == .file(path) })
        else {
            return
        }

        let clipView = scrollView.contentView
        let viewportHeight = clipView.bounds.height
        let desiredY = alignsTop ? slot.minY : slot.maxY - viewportHeight

        var targetBounds = clipView.bounds
        targetBounds.origin.y = desiredY
        let constrained = clipView.constrainBoundsRect(targetBounds).origin

        activeUserTogglePath = nil
        clipView.scroll(to: constrained)
        scrollView.reflectScrolledClipView(clipView)

        needsLayout = true
        layoutSubtreeIfNeeded()
    }
}
