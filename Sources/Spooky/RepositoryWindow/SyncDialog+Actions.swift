import SpookyKit
import SwiftUI

// MARK: - Preselection

extension SyncDialog {
    /// 变基的目标分支：入口预选的分支在候选里时用它，否则取 HEAD 的跟踪分支，再否则取第一个候选。
    ///
    /// - Returns: 分支的完整引用名；没有候选时为空字符串。
    static func rebaseTarget(preselection: String?, in session: RepositorySession) -> String {
        let head = session.headBranch
        let candidates = session.history.branches.filter { $0.id != head?.id }

        return candidates.first { $0.id == preselection }?.id
            ?? candidates.first { $0.id == head?.upstream }?.id
            ?? candidates.first?.id
            ?? ""
    }

    /// 推送任意版本的默认值：来源是预选的分支名或标签名，没有预选时是 HEAD。
    ///
    /// 分支推到它跟踪的远端与分支；标签推到同名标签。
    static func pushRevisionDefaults(
        preselection: String?,
        in session: RepositorySession
    ) -> (source: String, remote: String, destination: String) {
        let head = session.headBranch
        let tag = session.tags.first { $0.name == preselection }

        let branch: RepositoryReference? =
            if let preselection {
                session.history.branches.first { $0.isLocal && $0.name == preselection }
            } else {
                head
            }

        let source = preselection ?? session.status?.branch.head ?? session.status?.branch.oid ?? ""

        // 标签与没有跟踪关系的分支推到 HEAD 跟踪的远端，再否则推到第一个远端
        let remote = (branch ?? head)?.upstreamRemote.flatMap { $0 == "." ? nil : $0 }
            ?? session.history.snapshot?.remotes.first?.name
            ?? ""

        guard tag == nil else {
            return (source, remote, "refs/tags/" + source)
        }

        let destination = branch?.upstreamBranch.map { String($0.dropFirst("refs/heads/".count)) } ?? source
        return (source, remote, destination)
    }

    /// 安全强推的默认值：来源是入口预选的本地分支，没有预选或它已不在时是 HEAD 分支，再否则是第一个本地分支；
    /// 目标见 ``forcePushDestination(for:in:)``。
    ///
    /// - Parameter preselection: 入口预选的本地分支的完整引用名，如分支菜单里被点击的分支。
    static func forcePushDefaults(
        preselection: String?,
        in session: RepositorySession
    ) -> (source: String, destination: String) {
        let locals = session.history.branches.filter(\.isLocal)

        let source = locals.first { $0.id == preselection }?.id
            ?? session.headBranch?.id
            ?? locals.first?.id
            ?? ""

        return (source, forcePushDestination(for: source, in: session))
    }

    /// 安全强推的目标：所选本地分支跟踪的远端分支，没有时取第一个远端分支。
    ///
    /// - Parameter source: 所选本地分支的完整引用名。
    static func forcePushDestination(for source: String, in session: RepositorySession) -> String {
        let remotes = session.history.branches.filter(\.isRemote)
        let local = session.history.branches.first { $0.id == source }

        return remotes.first { $0.id == local?.upstream }?.id
            ?? remotes.first?.id
            ?? ""
    }
}

// MARK: - Actions

extension SyncDialog {
    /// 本地与远端分支。
    private var branches: [RepositoryReference] { session.history.branches }

    /// 远端跟踪分支。
    private var remoteBranches: [RepositoryReference] { branches.filter(\.isRemote) }

    /// 推送部分的选项：全部标签、子模块与跳过钩子。
    private var pushOptions: PushOptions {
        var options = PushOptions()
        options.allTags = pushAllTags
        options.skipHooks = skipHooks

        if pushSubmodules {
            options.submodules = SubmodulePushMode(rawValue: pushSubmoduleMode) ?? .onDemand
        }

        return options
    }

    /// 默认值取自入口的预选与 HEAD 的跟踪关系；没有远端或远端分支时在表单里说明。
    func prepare() {
        repository = session.repository
        let head = session.headBranch
        let tracked = remoteBranches.first { $0.id == head?.upstream }

        switch kind {
        case .sync:
            // 没有跟踪分支时取下拉里的第一项
            let first = ReferenceOrder.sorted(remoteBranches, in: session.history.snapshot).first
            source = tracked?.id ?? first?.id ?? ""

        case .rebase:
            source = Self.rebaseTarget(preselection: preselection, in: session)

        case .forcePush:
            (source, destination) = Self.forcePushDefaults(preselection: preselection, in: session)

        case .pushRevision:
            (source, remote, destination) = Self.pushRevisionDefaults(preselection: preselection, in: session)
        }

        if kind != .rebase, session.history.snapshot?.remotes.isEmpty != false {
            error = AppLocalization.text("sync.noRemotes")
        } else if [.sync, .forcePush].contains(kind), remoteBranches.isEmpty {
            error = AppLocalization.text("sync.noRemoteBranches")
        }
    }

    /// 计算强推的提交数与状态；所选分支一变就取消上一次计算。
    func loadLease() async {
        guard kind == .forcePush else {
            return
        }

        // 计数行与状态行的切换都经 `DialogAnimation`，对话框高度随之同步变化
        guard
            source.hasPrefix("refs/heads/"),
            destination.hasPrefix("refs/remotes/"),
            let runner = session.runner
        else {
            DialogAnimation.perform {
                lease = nil
                checkingLease = false
            }

            return
        }

        DialogAnimation.perform {
            lease = nil
            checkingLease = true
        }

        do {
            try await Task.sleep(for: .milliseconds(150))
            let result = try await RepositorySync(runner: runner)
                .forcePushPreview(branch: source, destination: destination)

            try Task.checkCancellation()
            DialogAnimation.perform { lease = result }
        } catch {
            if !Task.isCancelled {
                self.error = AppFailure(error: error, opening: false, location: session.repository).details
            }
        }

        if !Task.isCancelled {
            DialogAnimation.perform { checkingLease = false }
        }
    }

    /// 捕获表单值后开始执行并关闭 sheet；仓库暂不可写时表单保持打开，已填写的参数原样保留。
    func perform() {
        // 仓库已经切换时不把参数用到另一个仓库上
        guard session.repository == repository else {
            close()
            return
        }

        let started =
            switch kind {
            case .sync: startSync()
            case .rebase: startRebase()
            case .forcePush: startForcePush()
            case .pushRevision: startPushRevision()
            }

        if started {
            close()
        }
    }

    /// 同步当前分支与所选远端分支。
    private func startSync() -> Bool {
        guard
            let reference = remoteBranches.first(where: { $0.id == source }),
            let owner = session.history.snapshot?.remote(for: reference)
        else {
            return false
        }

        var options = SyncOptions()
        options.rebase = rebase
        options.verifySignatures = verify
        options.push = pushOptions

        let branch = "refs/heads/" + reference.id.dropFirst(("refs/remotes/" + owner.name + "/").count)
        return session.sync(remote: owner.name, branch: branch, options: options)
    }

    /// 把当前分支变基到所选分支上；被本地改动挡住时按设置询问先储藏。
    private func startRebase() -> Bool {
        let target = source
        let skipHooks = skipHooks

        return session.performGit(
            { runner, output in
                try await RepositorySync(runner: runner)
                    .rebase(onto: target, skipHooks: skipHooks, onOutput: output.receive)
            },
            title: AppLocalization.text("sync.rebaseHead"),
            progress: AppLocalization.text("workspaceProgress.rebase"),
            offersAutoStash: true,
            undo: .reversible,
            available: { $0.canRebase }
        )
    }

    /// 以对话框里核对过的远端版本为期望值，强推所选的本地分支。
    private func startForcePush() -> Bool {
        guard
            let lease,
            let local = branches.first(where: { $0.isLocal && $0.id == source }),
            let target = remoteBranches.first(where: { $0.id == destination })
        else {
            return false
        }

        return session.forcePush(local, to: target, lease: lease.destination, skipHooks: skipHooks)
    }

    /// 把所填版本推到所选远端的目标引用。
    private func startPushRevision() -> Bool {
        let revision = source.trimmingCharacters(in: .whitespaces)
        let target = destination.trimmingCharacters(in: .whitespaces)
        let remote = remote
        let skipHooks = skipHooks

        return session.performGit(
            { runner, output in
                _ = try await RepositorySync(runner: runner)
                    .push(
                        revision: revision,
                        remote: remote,
                        to: target,
                        skipHooks: skipHooks,
                        onOutput: output.receive
                    )
            },
            title: AppLocalization.text("sync.pushRevision"),
            target: .push(remote),
            touchesWorkingCopy: false,
            undo: .unrecorded,
            available: { $0.canPushRevision }
        )
    }
}
