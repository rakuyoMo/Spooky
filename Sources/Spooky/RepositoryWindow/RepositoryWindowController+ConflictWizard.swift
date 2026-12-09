import AppKit
import SpookyMacAdapters

// MARK: - Conflict Wizard

extension RepositoryWindowController {
    /// 冲突向导显示时右栏的最小宽度：两张卡片与间距再加两侧的边距。
    static let conflictWizardMinimumWidth: CGFloat = 452

    /// 工作区右栏是否显示冲突向导：只选中了一个冲突文件。
    var showsConflictWizard: Bool {
        session.activeView == .workingCopy && session.selectedEntry?.kind == .conflicted
    }

    /// 常规版式里冲突向导出现时右栏放宽到最小宽度，窗口不够宽时先压窄侧边栏与文件列表；离开后两者回到原来的宽度。
    /// 极窄版式里详情与窗口同宽，本来就放得下向导。
    ///
    /// 变化通知早于新值写入：这时的布局还是变化前的，先记下宽度，下一轮主线程再按新值调整并重新订阅。
    func observeConflictWizard() {
        withObservationTracking {
            _ = showsConflictWizard
        } onChange: { [weak self] in
            MainActor.assumeIsolated {
                self?.conflictWizardWillChange()
            }
        }
    }
}

// MARK: - Private

extension RepositoryWindowController {
    /// 向导是否显示即将变化：常规版式里向导还没有显示时记下侧边栏与文件列表的宽度，下一轮主线程再按新值调整。
    private func conflictWizardWillChange() {
        let wasShown = showsConflictWizard

        if !wasShown {
            widthsBeforeConflictWizard = layout == .regular
                ? (
                    outerSplit?.splitViewItems.first.flatMap {
                        $0.isCollapsed ? nil : $0.viewController.view.frame.width
                    },
                    workingCopySplit?.splitViewItems.first?.viewController.view.frame.width
                )
                : nil
        }

        Task { @MainActor [weak self] in
            self?.updateConflictWizardWidth(wasShown: wasShown)
            self?.observeConflictWizard()
        }
    }

    /// 常规版式里按向导现在是否显示设置右栏的最小宽度；向导刚离开时放回出现前的宽度。
    ///
    /// - Parameter wasShown: 变化前向导是否显示。
    private func updateConflictWizardWidth(wasShown: Bool) {
        guard layout == .regular, let detailItem = workingCopySplit?.splitViewItems.last else {
            return
        }

        let shows = showsConflictWizard

        detailItem.minimumThickness = shows
            ? Self.conflictWizardMinimumWidth
            : NSSplitViewItem.unspecifiedDimension

        guard wasShown, !shows, let widths = widthsBeforeConflictWizard else {
            return
        }

        // 先让放开的最小宽度生效，再移动分隔线
        window?.contentView?.layoutSubtreeIfNeeded()

        // 只恢复仍然显示着的固定分栏，浮层尺寸和隐藏状态不参与宽度恢复。
        if let sidebar = widths.sidebar, !(outerSplit?.splitViewItems.first?.isCollapsed ?? true) {
            outerSplit?.splitView.setPosition(sidebar, ofDividerAt: 0)
        }

        if let list = widths.list {
            workingCopySplit?.splitView.setPosition(list, ofDividerAt: 0)
        }
    }
}
