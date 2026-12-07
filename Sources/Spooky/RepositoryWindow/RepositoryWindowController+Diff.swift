import AppKit

// MARK: - Diff

extension RepositoryWindowController {
    /// View › Diff Context Lines：写入全局偏好，各窗口的 Diff 随偏好重新读取。
    @objc
    func setDiffContextLines(_ sender: NSMenuItem) {
        UserDefaults.standard.set(sender.tag, forKey: DiffPreferences.contextLinesKey)
    }

    /// View › Diff View 的各项：把这一项带着的视图写入全局偏好。
    @objc
    func setDiffViewMode(_ sender: NSMenuItem) {
        guard let mode = sender.representedObject as? DiffViewMode else {
            return
        }

        // 偏好里保存的是原始值；Diff 的宿主观察这个偏好，各窗口随即换成新的视图
        UserDefaults.standard.set(mode.rawValue, forKey: DiffViewMode.preferenceKey)
    }

    /// Diff 相关菜单项的可用性；不属于本组时返回空，交给其它分组判断。
    func diffAvailability(of item: any NSValidatedUserInterfaceItem) -> Bool? {
        switch item.action {
        case #selector(setDiffContextLines(_:)):
            if let item = item as? NSMenuItem {
                item.state = item.tag == DiffPreferences.options().contextLines ? .on : .off
            }

            return !showsManager && session.repository != nil

        case #selector(setDiffViewMode(_:)):
            // 带着的视图与偏好里的相同的那一项打勾
            if let item = item as? NSMenuItem {
                let mode = item.representedObject as? DiffViewMode
                item.state = mode == DiffViewMode.current() ? .on : .off
            }

            return !showsManager && session.repository != nil

        default:
            return nil
        }
    }
}
