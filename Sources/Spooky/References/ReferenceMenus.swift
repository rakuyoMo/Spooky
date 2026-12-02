import AppKit
import SpookyMacAdapters
import SwiftUI

// MARK: - BranchUpstreamMenus

/// 本地分支右键菜单里的跟踪一组：Track Upstream Branch 与 Track Parent Branch 两个子菜单，设了父分支时再加 Update Branch 一项。
struct BranchUpstreamMenus: View {
    /// 所在窗口的会话。
    let session: RepositorySession

    /// 右键的本地分支。
    let reference: RepositoryReference

    /// 两个子菜单，仓库不可写时整个子菜单不可用；Update Branch 落后父分支时才可用。
    var body: some View {
        Menu(AppLocalization.text("branch.tracking")) {
            BranchTrackingMenu(session: session, branch: reference)
        }
        .disabled(!session.canManage(reference))

        Menu(AppLocalization.text("branch.parent")) {
            BranchParentMenu(session: session, branch: reference)
        }
        .disabled(!session.canManage(reference))

        // 设了父分支时可以用父分支的新提交更新，按住 ⌥ 换成不开对话框的快速更新
        if session.parentBranch(of: reference) != nil {
            Button(AppLocalization.text("branch.updateNamed", reference.name)) {
                session.requestReference(.updateBranch(reference))
            }
            .disabled(!session.canUpdateBranch(reference))
            .modifierKeyAlternate(.option) {
                Button(AppLocalization.text("branch.quickUpdateNamed", reference.name)) {
                    session.updateBranch(reference, rebase: false)
                }
                .disabled(!session.canUpdateBranch(reference))
            }
        }
    }
}

// MARK: - BranchTrackingMenu

/// 跟踪子菜单：远端分支与本地分支两组，按版本候选的公共顺序排列，当前上游打勾且不可点；
/// 最后一项取消跟踪，配置的上游已不存在时打勾，没有上游时不可用。
struct BranchTrackingMenu: View {
    /// 所在窗口的会话。
    let session: RepositorySession

    /// 要设置上游的本地分支。
    let branch: RepositoryReference

    /// 两组分支各带一个不可点的组名。
    var body: some View {
        let branches = ReferenceOrder.candidates(session.history.branches, in: session.history.snapshot)

        Text(AppLocalization.text("branch.tracking.remoteBranches"))

        ForEach(branches.filter(\.isRemote)) { candidate($0) }

        Divider()

        Text(AppLocalization.text("branch.tracking.localBranches"))

        ForEach(branches.filter { $0.isLocal && $0.id != branch.id }) { candidate($0) }

        Divider()

        Toggle(
            AppLocalization.text("branch.tracking.remove"),
            isOn: Binding(get: { isUpstreamGone }, set: { _ in session.unsetUpstream(of: branch) })
        )
        .disabled(branch.upstream == nil)
    }

    /// 配置了上游，但它已不在引用里。
    private var isUpstreamGone: Bool {
        guard let upstream = branch.upstream else {
            return false
        }

        return !session.history.branches.contains { $0.id == upstream }
    }

    /// 一个候选上游；当前上游打勾且不可点。
    private func candidate(_ upstream: RepositoryReference) -> some View {
        let isCurrent = branch.upstream == upstream.id

        return Toggle(
            upstream.name,
            isOn: Binding(get: { isCurrent }, set: { _ in session.setUpstream(upstream, for: branch) })
        )
        .disabled(isCurrent)
    }
}

// MARK: - BranchParentMenu

/// 父分支子菜单：没有父分支时列出建议的父分支与跟踪其它父分支；已有父分支时显示它（打勾、不可点）与移除。
struct BranchParentMenu: View {
    /// 所在窗口的会话。
    let session: RepositorySession

    /// 要设置父分支的本地分支。
    let branch: RepositoryReference

    /// 按是否已有父分支选择一组菜单项。
    var body: some View {
        if let parent = session.history.snapshot?.metadata(for: branch.id).parent {
            // 父分支已被删除时仍写出记下的名字
            Toggle(BranchesReviewRow.shortName(parent), isOn: .constant(true))
                .disabled(true)

            Divider()

            Button(AppLocalization.text("branch.parent.remove")) {
                session.removeParent(of: branch)
            }
        } else {
            let candidates = suggestions

            ForEach(candidates) { suggestion in
                Button(suggestion.name) {
                    session.setParent(suggestion.id, of: branch)
                }
            }

            if !candidates.isEmpty {
                Divider()
            }

            Button(AppLocalization.text("branch.parent.setMenu")) {
                session.requestReference(.setParent(branch))
            }
        }
    }

    /// 建议的父分支：仓库的基准分支，即存在的 main、master 等标准名分支与其它分支设过的父分支，不含分支自己。
    private var suggestions: [RepositoryReference] {
        guard let snapshot = session.history.snapshot else {
            return []
        }

        let branches = session.history.branches

        return RepositoryReferences.baseBranches(in: snapshot)
            .filter { $0 != branch.id }
            .compactMap { id in branches.first { $0.id == id } }
    }
}

// MARK: - RemoteBranchManagementMenu

/// 远端分支右键菜单里的引用管理项：重命名与删除右键的这一个远端分支。
struct RemoteBranchManagementMenu: View {
    /// 所在窗口的会话。
    let session: RepositorySession

    /// 右键的远端分支。
    let reference: RepositoryReference

    /// 与上一组以分隔线隔开。
    var body: some View {
        Divider()

        Button(AppLocalization.text("reference.renameMenu", reference.name)) {
            session.requestReference(.renameBranch(reference))
        }
        .disabled(!session.canManage(reference))

        Button(AppLocalization.text("reference.deleteMenu", reference.name)) {
            session.requestReference(.deleteRemoteBranches([reference]))
        }
        .disabled(!session.canDeleteRemoteBranches([reference]))
    }
}

// MARK: - RemoteManagementMenu

/// 远端右键菜单里的引用管理项：推送全部标签、修改连接地址、删除、重命名与在浏览器中打开。
struct RemoteManagementMenu: View {
    /// 所在窗口的会话。
    let session: RepositorySession

    /// 右键的远端名。
    let remote: String

    /// 远端的地址能换算出网页地址；还没读出远端设置时为 false。
    let hasWebAddress: Bool

    /// 各组之间以分隔线隔开。
    var body: some View {
        Divider()

        Button(AppLocalization.text("tag.pushAll", remote)) {
            session.pushAllTags(to: remote)
        }
        .disabled(!session.canWrite || session.tags.isEmpty)

        Divider()

        Button(AppLocalization.text("remote.editConnection")) {
            session.requestReference(.editURL(remote: remote, push: false))
        }
        .disabled(!session.canWrite)

        Divider()

        Button(AppLocalization.text("reference.deleteMenu", remote)) {
            session.requestReference(.deleteRemotes([remote]))
        }
        .disabled(!session.canWrite)

        Button(AppLocalization.text("reference.renameMenu", remote)) {
            session.requestReference(.renameRemote(remote))
        }
        .disabled(!session.canWrite)

        Divider()

        Button(AppLocalization.text("remote.viewInBrowser", remote)) {
            session.openRemoteInBrowser(remote)
        }
        .disabled(!hasWebAddress)
    }
}

// MARK: - TagManagementMenu

/// 标签右键菜单里的引用管理项：发布、推送到指定位置、从它新建分支与删除右键的这一个标签。
struct TagManagementMenu: View {
    /// 所在窗口的会话。
    let session: RepositorySession

    /// 右键的标签。
    let reference: RepositoryReference

    /// 推送到指定位置的入口；由推送对话框提供。
    let pushTo: (RepositoryReference) -> Void

    /// 从标签新建分支的入口；由新建分支对话框提供。
    let createBranch: (RepositoryReference) -> Void

    /// 发布与推送一组，新建分支与删除一组。
    var body: some View {
        Button(AppLocalization.text("tag.publishMenu", reference.name)) {
            session.requestReference(.publishTag(reference.name))
        }
        .disabled(!session.canPublishTag)

        Button(AppLocalization.text("tag.pushToMenu", reference.name)) {
            pushTo(reference)
        }
        .disabled(!session.canPushRevision)

        Divider()

        Button(AppLocalization.text("tag.createBranch", reference.name)) {
            createBranch(reference)
        }
        .disabled(!session.canCreateBranchFromReference)

        Button(AppLocalization.text("reference.deleteMenu", reference.name)) {
            session.requestReference(.deleteTags([reference.name]))
        }
        .disabled(!session.canWrite)
    }
}

// MARK: - AddReferenceMenu

/// 侧边栏底栏 “+” 菜单里的引用管理项：新建标签与添加远端。
struct AddReferenceMenu: View {
    /// 所在窗口的会话。
    let session: RepositorySession

    /// 新建标签在新建分支之后，添加远端、子模块与工作树单独一组。
    var body: some View {
        Button(AppLocalization.text("tag.createMenu")) {
            session.requestReference(.createTag(revision: nil))
        }
        .disabled(!session.canCreateTag)

        Divider()

        Button(AppLocalization.text("remote.addMenu")) {
            session.requestReference(.addRemote)
        }
        .disabled(!session.canWrite)

        Button(AppLocalization.text("submodule.add.menu")) {
            session.requestSubmodule(.add)
        }
        .disabled(!session.canWrite)

        Button(AppLocalization.text("worktree.add.menu")) {
            session.requestWorktree(.add(revision: nil))
        }
        .disabled(!session.canWrite)
    }
}
