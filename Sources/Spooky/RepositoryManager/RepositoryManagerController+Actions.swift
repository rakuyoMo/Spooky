import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - Opening

extension RepositoryManagerController {
    /// 打开书签或工作树行指向的仓库；失效的书签同样经打开流程重试。
    ///
    /// - Parameters:
    ///   - location: 仓库的位置。
    ///   - inNewWindow: 是否显式在新窗口打开。
    func open(_ location: RepositoryLocation, inNewWindow: Bool) {
        coordinator?.openRepository(at: location, from: window, inNewWindow: inNewWindow)
    }

    /// 在 Finder 中显示仓库；服务器仓库不能直接打开时，sheet 挂在仓库管理所在的窗口上。
    func revealInFinder(_ location: RepositoryLocation) {
        guard let window else {
            return
        }

        coordinator?.showInFinder(location, from: window)
    }

    /// 复制路径：本机仓库是绝对路径，服务器仓库带主机前缀，避免与本机目录混淆。
    func copyPath(_ location: RepositoryLocation) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(location.displayPath, forType: .string)
    }

    /// 在所选终端程序中打开；服务器仓库经 SSH 进入远端路径。
    func openInTerminal(_ location: RepositoryLocation) {
        window?.openLocationInTerminal(location)
    }
}

// MARK: - Adding

extension RepositoryManagerController {
    /// 新建文件夹：有选中时放在第一个选中项之后，否则放在最外层的最前面；仅在真正建好后才选中并进入改名。
    func newGroup() {
        let anchor = selection.first.flatMap(bookmarks.bookmark)
        let parent = anchor.flatMap { bookmarks.parent(of: $0.id) }
        let index = anchor.flatMap { anchor in
            bookmarks.items.children(of: parent).firstIndex { $0.id == anchor.id }
        }

        do {
            let id = try bookmarks.addFolder(
                named: AppLocalization.text("bookmarks.newGroup"),
                into: parent,
                at: index.map { $0 + 1 } ?? 0
            )

            selection = [id]
            renameRequest = id
        } catch {
            presentBookmarkError(error)
        }
    }

    /// 选择一个或多个本机目录加入书签；选中文件夹时放进那个文件夹。
    func addRepositories() {
        guard let source = window, let sheetParent = source.window, sheetParent.attachedSheet == nil else {
            return
        }

        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = true
        panel.canCreateDirectories = false
        panel.prompt = AppLocalization.text("bookmarks.add.prompt")
        let folder = selectedFolder

        panel.beginSheetModal(for: sheetParent) { [weak self] response in
            guard response == .OK, !panel.urls.isEmpty, let self, let source = window else {
                return
            }

            coordinator?.addRepositories(panel.urls, from: source, into: folder)
        }
    }

    /// 从 Finder 拖入的目录加到指定的文件夹与位置。
    ///
    /// - Parameters:
    ///   - urls: 拖入的本机目录。
    ///   - folder: 目标文件夹；nil 表示最外层。
    ///   - index: 在文件夹里的位置；nil 表示放到最后。
    func addDropped(_ urls: [URL], into folder: Bookmark.ID?, at index: Int?) {
        guard let source = window else {
            return
        }

        coordinator?.addRepositories(urls, from: source, into: folder, at: index)
    }

    /// 添加服务器仓库的表单。
    func addServerRepository() {
        window?.addRemoteRepository()
    }

    /// 克隆对话框；克隆的书签放进选中的文件夹。
    ///
    /// - Parameter url: 预填的远端地址，如拖进来的 URL。
    func cloneRepository(url: String = "") {
        window?.presentClone(url: url, into: selectedFolder)
    }

    /// 在本机克隆 SVN，沿用仓库管理中的克隆进度与书签。
    func cloneSVNRepository() {
        let folder = selectedFolder

        window?.presentDialog { [weak self] close in
            SVNCloneDialog(close: close) { clone in
                self?.coordinator?.clones.start(clone, into: folder)
            }
        }
    }

    /// 在本机或服务器的目录里寻找仓库；勾选的仓库加入书签，放进选中的文件夹。
    func scanRepositories() {
        let folder = selectedFolder
        let hosts = HostDirectoryChoice.knownHosts(in: bookmarks)
        let existing = Set(bookmarks.repositories.compactMap(\.location))

        let hostEngine = session.engine.hosts

        window?.presentDialog { [weak self] close in
            ScanRepositoriesDialog(hosts: hosts, hostEngine: hostEngine, existing: existing, close: close) { locations in
                guard let self else {
                    return
                }

                for location in locations {
                    do {
                        try self.bookmarks.add(location, into: folder)
                    } catch {
                        self.presentBookmarkError(error)
                        break
                    }
                }
            }
        }
    }

    /// 新建本机仓库的对话框；建好的仓库放进选中的文件夹。
    func createRepository() {
        let folder = selectedFolder

        window?.presentDialog { [weak self] close in
            CreateRepositoryDialog(close: close) { [weak self] path in
                guard let self, let source = window else {
                    return
                }

                coordinator?.createRepository(at: path, from: source, into: folder, opening: true)
            }
        }
    }
}

// MARK: - Editing

extension RepositoryManagerController {
    /// 文件夹的子项按名称排序。
    func sortChildren(of id: Bookmark.ID) {
        do {
            try bookmarks.sortChildren(of: id)
        } catch {
            presentBookmarkError(error)
        }
    }

    /// 书签所在的文件夹按名称排序；在最外层时排最外层。
    func sortParentFolder(of id: Bookmark.ID) {
        do {
            try bookmarks.sortChildren(of: bookmarks.parent(of: id))
        } catch {
            presentBookmarkError(error)
        }
    }

    /// 将书签持久化或结构错误以本地化错误框呈现给用户。
    func presentBookmarkError(_ error: any Error) {
        window?.showFailure(AppFailure(error: error, opening: false, location: nil, writing: true))
    }
}
