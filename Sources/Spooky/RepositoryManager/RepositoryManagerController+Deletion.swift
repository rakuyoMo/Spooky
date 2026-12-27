import AppKit
import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - Deletion

extension RepositoryManagerController {
    /// 没能移进废纸篓的一个仓库与原因。
    typealias TrashFailure = (location: RepositoryLocation, reason: String)

    /// 要删的书签里可以移进废纸篓的仓库：文件夹按里面各层的书签展开，取服务器仓库与目录还在的本机仓库，同一位置只算一次。
    static func repositoryFolders(in targets: [Bookmark]) -> [RepositoryLocation] {
        var seen = Set<RepositoryLocation>()

        return targets.repositories
            .filter { !$0.isLocalDirectoryGone }
            .compactMap(\.location)
            .filter { seen.insert($0).inserted }
    }

    /// 没能移进废纸篓的说明：骨架的提示版，只有 Close；说明下面空一行，逐行写出仓库与原因。
    /// 本机仓库的家目录缩写成 `~`，服务器仓库写带主机前缀的位置。
    ///
    /// - Parameters:
    ///   - failures: 没能移走的仓库与原因，按处理的先后排列。
    ///   - close: 关掉提示。
    static func trashFailureNotice(
        _ failures: [TrashFailure],
        close: @escaping () -> Void
    ) -> DialogLayout<EmptyView, EmptyView> {
        let lines = failures.map { failure in
            let location = failure.location.host == nil
                ? HomePath.abbreviated(failure.location.path)
                : failure.location.displayPath

            return location + " — " + failure.reason
        }

        return DialogLayout(
            title: AppLocalization.text("bookmarks.trashFailed.title"),
            message: AppLocalization.text("bookmarks.trashFailed.message") + "\n\n" + lines.joined(separator: "\n"),
            submitTitle: AppLocalization.text("action.close"),
            cancel: nil,
            submit: close
        )
    }

    /// 删除目标发生并发变动导致快照过期时的提示框：告知用户列表已刷新，请核对最新书签后再重新确认删除。
    ///
    /// - Parameter close: 关闭提示框。
    static func deletionConflictNotice(close: @escaping () -> Void) -> DialogLayout<EmptyView, EmptyView> {
        DialogLayout(
            title: AppLocalization.text("bookmarks.delete.conflict.title"),
            message: AppLocalization.text("bookmarks.delete.conflict.message"),
            submitTitle: AppLocalization.text("action.ok"),
            cancel: nil,
            submit: close
        )
    }

    /// 删除书签：入口处立即捕获各目标的书签子树与父文件夹快照；
    /// 若包含服务器仓库或目录还在的本机仓库则弹出确认框，只剩空文件夹与目录已不存在的本机仓库时直接按快照删除。
    func confirmDelete(_ ids: [Bookmark.ID]) {
        let targets = captureDeleteTargets(for: ids)

        guard !targets.isEmpty else {
            return
        }

        guard !Self.repositoryFolders(in: targets.map(\.bookmark)).isEmpty else {
            _ = delete(targets, requirePersisted: false)
            return
        }

        window?.presentDialog { close in
            deleteBookmarksPrompt(targets: targets, close: close)
        }
    }

    /// 删除书签的询问：在构建询问框的瞬间冻结各书签子树与父文件夹快照，随后委托结构化目标入口。
    ///
    /// - Parameters:
    ///   - targets: 要删除的书签。
    ///   - close: 关闭询问。
    func deleteBookmarksPrompt(_ targets: [Bookmark], close: @escaping () -> Void) -> ConfirmationDialog {
        let deleteTargets = targets.map { bookmark in
            BookmarkDeleteTarget(bookmark: bookmark, parentID: bookmarks.parent(of: bookmark.id))
        }

        return deleteBookmarksPrompt(targets: deleteTargets, close: close)
    }

    /// 删除书签的询问：冻结确认时刻的目标快照与可移入废纸篓列表；
    /// 勾选同时移入废纸篓时要求删除必须成功落盘（`.persisted`）才允许移动目录，防止未提交或过期快照触发副作用。
    ///
    /// - Parameters:
    ///   - targets: 确认删除时刻捕获的书签子树与父文件夹快照列表。
    ///   - close: 关闭询问。
    func deleteBookmarksPrompt(
        targets: [BookmarkDeleteTarget],
        close: @escaping () -> Void
    ) -> ConfirmationDialog {
        let snapshots = targets.map(\.bookmark)
        let folders = Self.repositoryFolders(in: snapshots)
        let movable = folders.filter { !bookmarks.isDirectoryGone($0) }

        let message = folders.contains { $0.host != nil }
            ? AppLocalization.text("bookmarks.delete.noteServer")
            : AppLocalization.text("bookmarks.delete.note")

        // 置灰时照旧按全部仓库写个数
        let count = movable.isEmpty ? folders.count : movable.count

        let checkbox = count == 1
            ? AppLocalization.text("bookmarks.delete.trash")
            : AppLocalization.text("bookmarks.delete.trashMultiple", count)

        return ConfirmationDialog(
            title: snapshots.count == 1
                ? AppLocalization.text("bookmarks.delete.title", snapshots[0].displayName)
                : AppLocalization.text("bookmarks.delete.titleMultiple", snapshots.count),
            message: message,
            submitTitle: AppLocalization.text("bookmarks.delete.submit"),
            checkbox: checkbox,
            isCheckboxEnabled: !movable.isEmpty,
            close: close
        ) { [weak self] checked in
            guard let self, let disposition = delete(targets, requirePersisted: checked) else {
                return
            }

            if checked, disposition == .persisted, !movable.isEmpty {
                moveToTrash(movable)
            }
        }
    }
}

// MARK: - Private

extension RepositoryManagerController {
    /// 将废纸篓移动失败的结构化原因转换为面向用户的本地化说明。
    private static func localizedReason(for failure: RepositoryFolderTrash.Failure) -> String {
        switch failure {
        case .protected:
            AppLocalization.text("bookmarks.trashFailed.protected")

        case .core(let core):
            FailureLocalizer.localize(core).title

        case .localSystem(let description):
            description
        }
    }

    /// 从当前书签树捕获指定标识列表的完整子树与父文件夹快照。
    private func captureDeleteTargets(for ids: [Bookmark.ID]) -> [BookmarkDeleteTarget] {
        ids.compactMap { id in
            guard let bookmark = bookmarks.bookmark(id) else {
                return nil
            }

            return BookmarkDeleteTarget(bookmark: bookmark, parentID: bookmarks.parent(of: id))
        }
    }

    /// 按快照原子删除书签并清理已不存在的选中项；遇并发冲突时已刷新最新列表并展示专用冲突提示，返回 `nil`。
    @discardableResult
    private func delete(_ targets: [BookmarkDeleteTarget], requirePersisted: Bool) -> PersistenceDisposition? {
        do {
            let disposition = try bookmarks.deleteTargets(targets, requirePersisted: requirePersisted)
            selection.removeAll { bookmarks.bookmark($0) == nil }
            return disposition
        } catch BookmarkMutationError.conflict {
            selection.removeAll { bookmarks.bookmark($0) == nil }
            window?.presentDialog { close in
                Self.deletionConflictNotice(close: close)
            }
            return nil
        } catch {
            presentBookmarkError(error)
            return nil
        }
    }

    /// 在后台把仓库文件夹逐个移进废纸篓；全部处理完后，有没移走的弹出错误框逐行列出。
    ///
    /// 克隆中的仓库先停止克隆、等它结束，再移走还在的目录；为移动而建立的服务器连接，没有窗口在用时交还。
    private func moveToTrash(_ locations: [RepositoryLocation]) {
        let trash = folderTrash
        let clones = coordinator?.clones

        trashTask = Task { [weak window, weak coordinator] in
            var failures: [TrashFailure] = []

            for location in locations {
                await clones?.unfinished(at: location)?.stop()

                if let failure = await trash.move(location) {
                    failures.append((location, Self.localizedReason(for: failure)))
                }

                coordinator?.releaseConnection(location)
            }

            if !failures.isEmpty, let sheetParent = window?.window {
                DialogWindow.present(on: sheetParent) { close in
                    Self.trashFailureNotice(failures, close: close)
                }
            }

            return failures
        }
    }
}
