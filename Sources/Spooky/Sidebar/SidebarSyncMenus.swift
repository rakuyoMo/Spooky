import SpookyMacAdapters
import SwiftUI

// MARK: - BranchSyncMenu

/// 分支右键菜单里的拉取与推送；按住 ⌥ 时换成跳过对话框的快速操作。
///
/// HEAD 分支是 Pull…、Push…、Force Push with Lease… 与 Sync…，快速版本以它的跟踪分支为对象，没有跟踪分支时不提供；
/// 其它本地分支只有 Force Push with Lease…，能快进时另有快进；本地分支随后另起一组 Publish “X”… 与 Push “X” To…。
/// 远端分支是 Pull “X”…，快速版本把它并入 HEAD。
struct BranchSyncMenu: View {
    /// 所在窗口的会话。
    let session: RepositorySession

    /// 右键的分支。
    let reference: RepositoryReference

    /// 打开推送、拉取等参数对话框。
    let request: (RepositoryActionRequest) -> Void

    /// 按分支种类选择菜单项。
    var body: some View {
        if reference.isRemote {
            Button(AppLocalization.text("branch.pullMenu", reference.name)) {
                request(RepositoryActionRequest(kind: .pull, reference: reference.id))
            }
            .disabled(!session.canPull(from: reference))
            .quickAlternate(
                AppLocalization.text("sync.quickPullNamed", reference.name),
                enabled: session.canPull(from: reference)
            ) {
                session.quickPull(from: reference)
            }
        } else {
            if reference.name == session.status?.branch.head {
                headItems
            } else {
                forcePush

                // 只落后于上游、没有自己的提交时可以快进
                if session.canFastForward(reference) {
                    Button(AppLocalization.text("branch.fastForward", reference.name)) {
                        session.fastForward(reference)
                    }
                }
            }

            Divider()

            publishItems
        }
    }

    /// HEAD 分支：拉取、推送、安全强推与同步，除安全强推外各带以跟踪分支为对象的快速版本。
    @ViewBuilder
    private var headItems: some View {
        let upstream = session.upstreamName(of: reference)

        Button(AppLocalization.text("sync.pullMenu")) {
            request(RepositoryActionRequest(kind: .pull))
        }
        .disabled(!session.canPull)
        .quickAlternate(
            upstream.map { AppLocalization.text("sync.quickPullInto", $0, reference.name) },
            enabled: session.canPull
        ) {
            session.quickPull()
        }

        Button(AppLocalization.text("workspace.pushMenu")) {
            request(RepositoryActionRequest(kind: .push, localBranch: reference.name))
        }
        .disabled(!session.canPush(reference))
        .quickAlternate(
            upstream.map { AppLocalization.text("sync.quickPushNamed", reference.name, $0) },
            enabled: session.canQuickPush(reference)
        ) {
            session.quickPush(reference)
        }

        forcePush

        Button(AppLocalization.text("sync.syncMenu")) {
            session.requestSyncDialog(.sync)
        }
        .disabled(!session.canSync)
        .quickAlternate(
            upstream.map { AppLocalization.text("sync.quickSyncNamed", reference.name, $0) },
            enabled: session.canQuickPush(reference) && session.canPull
        ) {
            session.quickSync()
        }
    }

    /// 安全强推这个本地分支：对话框预选它与它的跟踪分支，不换成 HEAD；没有仍存在的远端上游时不可用。
    private var forcePush: some View {
        Button(AppLocalization.text("sync.forcePushMenu")) {
            session.requestSyncDialog(.forcePush, preselecting: reference.id)
        }
        .disabled(!session.canForcePush(reference))
    }

    /// 发布这一个分支，以及把它推到指定的远端引用。
    @ViewBuilder
    private var publishItems: some View {
        Button(AppLocalization.text("branch.publishMenu", reference.name)) {
            request(RepositoryActionRequest(kind: .publish, localBranch: reference.name))
        }
        .disabled(!session.canPush(reference))

        Button(AppLocalization.text("branch.pushToMenu", reference.name)) {
            session.requestSyncDialog(.pushRevision, preselecting: reference.name)
        }
        .disabled(!session.canPushRevision)
    }
}

// MARK: - BranchIntegrationMenu

/// HEAD 分支右键菜单里的合并与变基一组；按住 ⌥ 时换成跳过对话框的快速操作，快速版本以它的跟踪分支为对象，没有跟踪分支时不提供。
///
/// 其它分支的菜单没有合并与变基：把它并入 HEAD 经 HEAD 分支的菜单或拖放。
struct BranchIntegrationMenu: View {
    /// 所在窗口的会话。
    let session: RepositorySession

    /// 右键的分支。
    let reference: RepositoryReference

    /// 打开合并的参数对话框。
    let request: (RepositoryActionRequest) -> Void

    /// 只有 HEAD 分支有这一组：选版本合并、选分支变基与变基到别处。
    var body: some View {
        if let head = session.status?.branch.head, reference.isLocal, reference.name == head {
            let upstream = session.upstreamName(of: reference)

            Button(AppLocalization.text("workspace.mergeMenu")) {
                request(RepositoryActionRequest(kind: .merge))
            }
            .disabled(!session.canMerge)
            .quickAlternate(
                upstream.map { AppLocalization.text("sync.quickMergeInto", $0, head) },
                enabled: session.canMerge
            ) {
                session.quickMerge()
            }

            Button(AppLocalization.text("workspace.rebaseMenu")) {
                session.requestSyncDialog(.rebase)
            }
            .disabled(!session.canRebase)
            .quickAlternate(
                upstream.map { AppLocalization.text("sync.quickRebaseOn", head, $0) },
                enabled: session.canRebase
            ) {
                session.quickRebase()
            }

            Button(AppLocalization.text("branch.rebaseOntoMenu")) {
                session.requestRebaseOnto()
            }
            .disabled(!session.canRewrite)
        }
    }
}

// MARK: - Quick Alternates

extension RepositorySession {
    /// 本地分支跟踪的分支的显示名，如 `origin/main`；没有跟踪分支时为 nil。
    func upstreamName(of branch: RepositoryReference) -> String? {
        guard let upstream = branch.upstream else {
            return nil
        }

        return history.snapshot?.references.first { $0.id == upstream }?.name ?? upstream
    }

    /// 快速推送需要可推送的本地分支，且它跟踪远端上的分支。
    func canQuickPush(_ branch: RepositoryReference) -> Bool {
        guard canPush(branch), let remote = branch.upstreamRemote, remote != "." else {
            return false
        }

        return branch.upstreamBranch?.hasPrefix("refs/heads/") ?? false
    }
}

extension View {
    /// 按住 ⌥ 时把这一项换成跳过对话框的快速操作；标题为 nil 时没有备选项。
    @ViewBuilder
    func quickAlternate(_ title: String?, enabled: Bool, perform: @escaping () -> Void) -> some View {
        if let title {
            modifierKeyAlternate(.option) {
                Button(title, action: perform)
                    .disabled(!enabled)
            }
        } else {
            self
        }
    }
}
