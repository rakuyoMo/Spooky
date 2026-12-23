import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - Clone

extension RepositoryWindowController {
    /// 窗口正在显示仓库管理时返回对应的管理器控制器；其余页面为 nil。
    var repositoryManager: RepositoryManagerController? {
        guard showsManager else {
            return nil
        }

        return (outerSplit?.splitViewItems.first?.viewController as? BookmarkSidebarController)?.manager
    }

    /// 窗口正在全屏显示克隆进度页时返回对应的克隆活动；其余页面为 nil。
    var cloneProgressActivity: CloneActivity? {
        (window?.contentViewController as? NSHostingController<CloneProgressView>)?.rootView.activity
    }

    /// 弹出克隆对话框：不挂在本窗口上，是应用级的模态窗口；开始后克隆在后台进行，书签立即出现在仓库管理里。
    ///
    /// - Parameters:
    ///   - url: 预填的远端地址，如拖进来的 URL。
    ///   - folder: 书签放进的文件夹；nil 表示最外层。
    func presentClone(url: String = "", into folder: Bookmark.ID? = nil) {
        guard let coordinator else {
            return
        }

        // 等待菜单关闭及当前事件或 SwiftUI 手势分发完成后再进入模态循环，避免弹窗控件被外层手势拦住或拖影
        MenuAction.afterDismissal { [weak coordinator] in
            guard let coordinator, NSApp.modalWindow == nil else {
                return
            }

            let hosts = HostDirectoryChoice.knownHosts(in: coordinator.bookmarks)

            DialogWindow.present(on: nil) { close in
                CloneRepositoryDialog(
                    url: url,
                    hosts: hosts,
                    hostEngine: coordinator.engine.hosts,
                    mounter: .live(transport: coordinator.engine.transport),
                    close: close
                ) { clone, localLocation in
                    coordinator.clones.start(clone, into: folder, localLocation: localLocation)
                }
            }
        }
    }

    /// 打开还在克隆的仓库时，整个窗口换成克隆进度页；完成后在本窗口打开仓库。
    func showCloneProgress(_ activity: CloneActivity) {
        let page = NSHostingController(rootView: CloneProgressView(
            activity: activity,
            retry: { [weak self] in self?.coordinator?.clones.restart(activity) },
            finished: { [weak self] in
                guard let self else {
                    return
                }

                coordinator?.openClonedRepository(activity, from: self)
            }
        ))
        page.sizingOptions = [.minSize]

        showPage(page, title: activity.name)
    }
}
