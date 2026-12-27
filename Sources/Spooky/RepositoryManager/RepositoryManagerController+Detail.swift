import AppKit
import SpookyDomain
import SpookyMacAdapters
import SwiftUI

// MARK: - Detail Editing

extension RepositoryManagerController {
    /// 详情区的写操作能否开始：概况已读出，且同一仓库没有执行中或排队的写操作；详情区的写入不排队。
    var canEditDetail: Bool {
        guard let detailLocation, case .loaded = detailState else {
            return false
        }

        return session.engine.writeQueue.isIdle(detailLocation)
    }

    /// 编辑位置的对话框，预填书签现在的位置。
    func editLocation(of bookmark: Bookmark) {
        guard let location = bookmark.location else {
            return
        }

        let hosts = session.engine.hosts

        window?.presentDialog { [weak self] close in
            EditLocationDialog(location: location, hosts: hosts, close: close) { edited in
                await self?.relocate(bookmark.id, to: edited)
            }
        }
    }

    /// 验证新位置并让书签改指过去，名称、所在的文件夹与打开时间都保留；详情区随之读取新位置。
    ///
    /// - Parameters:
    ///   - id: 要改的书签。
    ///   - location: 新位置。
    /// - Returns: 没能改时给对话框错误区的说明；改好时为 nil。
    func relocate(_ id: Bookmark.ID, to location: RepositoryLocation) async -> String? {
        let repository: RepositoryLocation

        // 与打开仓库相同的验证；没通过或被取消时交还为它建立的连接
        do {
            repository = try await session.engine.hosts.verify(location)
            try Task.checkCancellation()
        } catch {
            coordinator?.releaseConnection(location)
            return AddRemoteRepositoryView.notice(for: AppFailure(error: error, opening: true, location: location))
        }

        // 新位置已是另一个书签时不改，避免两个书签指向同一个仓库
        if let existing = bookmarks.bookmark(for: repository), existing.id != id {
            coordinator?.releaseConnection(repository)
            return AppLocalization.text("bookmarks.location.exists")
        }

        // 验证期间书签在别的窗口被删掉时没有可改的
        guard let original = bookmarks.bookmark(id)?.location else {
            coordinator?.releaseConnection(repository)
            return nil
        }

        do {
            try bookmarks.relocate(original, to: repository)
        } catch {
            coordinator?.releaseConnection(repository)
            return AppFailure(error: error, opening: false, location: repository, writing: true).message
        }

        // 选中的书签没变，选中的位置与详情区要自己跟到新位置；验证建立的连接由详情区接着用
        session.selectedRecentLocation = selectedRepository?.location
        updateDetail()
        return nil
    }

    /// 编辑描述的对话框，预填当前描述。
    func editDescription() {
        guard canEditDetail, let location = detailLocation, case .loaded(let summary, _) = detailState else {
            return
        }

        window?.presentDialog { [weak self] close in
            EditDescriptionDialog(text: summary.description ?? "", close: close) { text in
                self?.write(location, operation: .settings(.editDescription)) { hosts in
                    try await hosts.setRepositoryDescription(text, at: location)
                }
            }
        }
    }

    /// 编辑仓库身份的对话框，预填当前提交人。
    func editIdentity() {
        guard canEditDetail, let location = detailLocation, case .loaded(let summary, _) = detailState else {
            return
        }

        window?.presentDialog { [weak self] close in
            EditIdentityDialog(
                name: summary.committer?.name ?? "",
                email: summary.committer?.email ?? "",
                close: close
            ) { name, email in
                self?.write(location, operation: .settings(.editIdentity)) { hosts in
                    try await hosts.applyIdentity(name: name, email: email, signingKey: nil, at: location)
                }
            }
        }
    }

    /// 删除仓库本地配置里的提交人，此后提交用全局身份。
    func clearIdentity() {
        guard canEditDetail, let location = detailLocation else {
            return
        }

        write(location, operation: .settings(.clearIdentity)) { hosts in
            try await hosts.clearIdentity(at: location)
        }
    }

    /// 选用身份档案：说明要写入的配置项与位置，确认后写进仓库本地配置。
    func applyProfile(_ profile: UserProfile) {
        guard canEditDetail, let location = detailLocation else {
            return
        }

        window?.presentDialog { close in
            applyProfilePrompt(profile, to: location, close: close)
        }
    }

    /// 选用身份档案的询问：说明写出要写入的配置项与仓库，主按钮是 Use Profile；确认后写进仓库本地配置。
    ///
    /// - Parameters:
    ///   - profile: 要选用的身份档案。
    ///   - location: 详情区的仓库。
    ///   - close: 关闭询问。
    func applyProfilePrompt(
        _ profile: UserProfile,
        to location: RepositoryLocation,
        close: @escaping () -> Void
    ) -> ConfirmationDialog {
        let keys = profile.signingKey == nil
            ? "user.name, user.email"
            : "user.name, user.email, user.signingkey, gpg.format"

        return ConfirmationDialog(
            title: AppLocalization.text("profiles.apply"),
            message: location.host == nil
                ? AppLocalization.text("profiles.apply.local", keys, location.displayPath)
                : AppLocalization.text("profiles.apply.remote", keys, location.displayPath),
            submitTitle: AppLocalization.text("profiles.apply.submit"),
            close: close
        ) { [weak self] _ in
            self?.write(location, operation: .settings(.applyProfile)) { hosts in
                try await hosts.applyIdentity(
                    name: profile.name,
                    email: profile.email,
                    signingKey: profile.signingKey,
                    at: location
                )
            }
        }
    }

    /// 写入仓库：仓库空闲时登记为执行中的写操作，不建 Activity 记录，失败时显示原文；期间各窗口提交的写操作排在它后面。
    /// 结束后重读概况，显示同一仓库的窗口随之刷新。
    ///
    /// - Parameters:
    ///   - location: 详情区的仓库。
    ///   - operation: 写操作的结构化描述符。
    ///   - action: 经主机引擎完成的写入。
    private func write(
        _ location: RepositoryLocation,
        operation: OperationDescriptor,
        action: @escaping @Sendable (HostEngine) async throws -> Void
    ) {
        let write = RepositoryWrite(
            location: location,
            session: nil,
            operation: operation,
            touchesWorkingCopy: false
        )

        let queue = session.engine.writeQueue
        let hosts = session.engine.hosts

        guard queue.begin(write) else {
            return
        }

        Task { [weak self, engine = session.engine] in
            do {
                try await action(hosts)

                // 成功写入后先使撤销栈降级并通知同仓窗口刷新，再释放写队列以保证后续排队项看到最新状态。
                engine.undoHistory(for: location).recordIrreversible(operation)

                if let self, let window {
                    coordinator?.repositoryChanged(location, by: window)
                }

                queue.finish(write)
                self?.reloadDetail()
            } catch {
                if error is RemoteConnectionError {
                    queue.disconnected(location)
                } else {
                    queue.failed(write)
                }

                queue.finish(write)
                self?.window?.showFailure(AppFailure(error: error, opening: false, location: location, writing: true))
                self?.reloadDetail()
            }
        }
    }
}
