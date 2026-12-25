import Foundation
import SpookyMacAdapters

// MARK: - SyncPreferences

/// 获取、拉取、推送与合并对话框记住的选项；经持久化端口读取，供快速操作与自动获取沿用。
enum SyncPreferences {
    /// 拉取以变基代替合并。
    static func pullRebase(in persistence: any PersistencePort) -> Bool {
        EngineSettings.load(from: persistence).pullUseRebase
    }

    /// 拉取时校验取回提交的签名。
    static func pullVerifySignatures(in persistence: any PersistencePort) -> Bool {
        EngineSettings.load(from: persistence).pullVerifySignatures
    }

    /// 推送的全部标签与子模块选项；跳过钩子不记忆。
    static func push(in persistence: any PersistencePort) -> PushOptions {
        EngineSettings.load(from: persistence).pushOptions
    }

    /// 合并的提交方式与签名校验；跳过钩子不记忆。
    static func merge(in persistence: any PersistencePort) -> MergeOptions {
        EngineSettings.load(from: persistence).mergeOptions
    }

    /// 获取对话框是否获取全部远端；没有保存值时不勾。
    static func fetchAllRemotes(in persistence: any PersistencePort) -> Bool {
        EngineSettings.load(from: persistence).fetchAllRemotes
    }

    /// 跳过对话框的获取（快速获取、自动获取与 Fetch All）的选项：清理与递归子模块读获取对话框保存的偏好，
    /// 清理没有保存值时勾选；全部标签只作用于在对话框里发起的获取。
    static func fetchOptions(in persistence: any PersistencePort) -> (prune: Bool, submodules: Bool) {
        let settings = EngineSettings.load(from: persistence)
        return (settings.fetchPrune, settings.fetchSubmodules)
    }
}

// MARK: - SyncProgress

/// 一次同步走到了哪一步：每步开始时更新 Activity 记录的结构化状态，推送另起一条记录；失败时返回结构化进度补充信息。
@MainActor
final class SyncProgress {
    /// 正在执行的步骤。
    private(set) var step: SyncStep? = nil

    /// 推送那一步另起的记录连接的对象。
    private let push: ActivityTarget

    /// 停在哪一步、哪些步骤已完成的结构化补充信息；还没开始任何步骤时为 nil。
    var failureNote: FailureNoteDescriptor? {
        guard let step else {
            return nil
        }

        let completed = SyncStep.allCases.filter { $0 < step }

        guard !completed.isEmpty else {
            return .syncStoppedFirst(step)
        }

        return .syncStopped(step, completed: completed)
    }

    /// 为一次同步记录进度。
    ///
    /// - Parameter push: 推送那一步另起的记录连接的对象。
    init(push: ActivityTarget) {
        self.push = push
    }

    /// 记下开始的步骤，把正在写入的 Activity 记录的状态换成这一步。
    ///
    /// 获取与拉取写在同步开始时的拉取记录里，推送另起一条推送记录。
    func begin(_ step: SyncStep, context: WriteContext) {
        self.step = step

        if step == .push {
            context.send(.next(push))
        }

        context.send(.status(.syncStep(step)))
    }
}

// MARK: - Sync & Quick Actions

extension RepositorySession {
    /// Sync HEAD 对话框的入口只要可同步的当前分支；没有远端或远端分支时也能打开，由对话框禁止提交。
    var canSync: Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        return engineHandle.canSync
    }

    /// 变基当前分支需要可同步的当前分支与其它分支，规则与合并相同。
    var canRebase: Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        _ = history.snapshot
        return engineHandle.canRebase
    }

    /// 把任意版本推到远端引用的对话框入口：仓库至少有一个提交；没有远端时也能打开，由对话框禁止提交。
    var canPushRevision: Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        return engineHandle.canPushRevision
    }

    /// HEAD 所在的本地分支；分离或未出生时为 nil。
    var headBranch: RepositoryReference? {
        guard let head = status?.branch.head else {
            return nil
        }

        return history.branches.first { $0.id == "refs/heads/" + head }
    }

    /// 同步当前分支与所选远端分支：依次获取、拉取、推送，Activity 的状态随步骤变化，失败时说明停在哪一步；
    /// 拉取那一步工作区显示整页进度。
    ///
    /// - Parameters:
    ///   - remote: 远端名。
    ///   - branch: 远端上的完整分支引用名。
    /// - Returns: 是否已开始执行。
    @discardableResult
    func sync(remote: String, branch: String, options: SyncOptions) -> Bool {
        // 拉取与推送各记一条，标题都只写远端分支；当前分支与它不同名时，传给 git 的仍是从当前分支推过去的 refspec
        let progress = SyncProgress(push: .push(remote, refspec: branch))
        let request = generation

        return performGit(
            { [weak self] runner, output in
                let session = self

                try await RepositorySync(runner: runner)
                    .sync(
                        remote: remote,
                        branch: branch,
                        options: options,
                        onStep: { step in
                            await progress.begin(step, context: output)

                            // 整页进度只在拉取这一步显示，获取与推送不改动工作区
                            await session?.showWorkspaceProgress(
                                step == .pull ? .syncPull : nil,
                                request: request
                            )
                        },
                        onOutput: output.receive
                    )
            },
            operation: .sync(.sync),
            target: .pull(remote, refspec: branch),
            offersAutoStash: true,
            undo: .unrecorded,
            failureNote: { progress.failureNote },
            available: { $0.canSync }
        )
    }

    /// 以核对过的远端版本为期望值，把指定的本地分支强推到远端分支；远端已不是这个版本时 Git 拒绝推送，不退回无条件强推。
    ///
    /// - Parameters:
    ///   - branch: 强推的本地分支，可以不是 HEAD 分支。
    ///   - target: 被覆盖的远端跟踪分支。
    ///   - lease: 期望远端分支仍指向的提交。
    ///   - skipHooks: 是否跳过推送钩子。
    /// - Returns: 是否已开始执行。
    @discardableResult
    func forcePush(
        _ branch: RepositoryReference,
        to target: RepositoryReference,
        lease: String,
        skipHooks: Bool
    ) -> Bool {
        guard branch.isLocal, let parts = remoteParts(of: target) else {
            return false
        }

        let local = branch.name
        let (remote, name) = parts

        var settings = PushOptions()
        settings.skipHooks = skipHooks
        let options = settings

        return performGit(
            { runner, output in
                _ = try await RepositorySync(runner: runner)
                    .push(
                        branch: local,
                        remote: remote,
                        destination: name,
                        setUpstream: false,
                        options: options,
                        lease: lease,
                        onOutput: output.receive
                    )
            },
            operation: .sync(.forcePush),
            target: .push(remote, refspec: "refs/heads/" + local + ":refs/heads/" + name),
            touchesWorkingCopy: false,
            undo: .unrecorded,
            available: { $0.canForcePush(branch) }
        )
    }

    /// Push Branch 对话框的推送：只把这个本地分支推到这个远端分支，普通推送，不设上游，
    /// 不带标签、子模块与钩子选项；Git 照常拒绝非快进。
    ///
    /// - Parameters:
    ///   - branch: 推送的本地分支，可以不是 HEAD 分支。
    ///   - target: 目标远端跟踪分支。
    /// - Returns: 是否已开始执行；本地分支不是本地分支、或目标不是已配置远端上的分支时为 false。
    @discardableResult
    func pushBranch(_ branch: RepositoryReference, to target: RepositoryReference) -> Bool {
        guard branch.isLocal, let parts = remoteParts(of: target) else {
            return false
        }

        let local = branch.name
        let (remote, name) = parts

        return performGit(
            { runner, output in
                _ = try await RepositorySync(runner: runner)
                    .push(
                        branch: local,
                        remote: remote,
                        destination: name,
                        setUpstream: false,
                        options: PushOptions(),
                        lease: nil,
                        onOutput: output.receive
                    )
            },
            operation: .sync(.push),
            target: .push(remote, refspec: "refs/heads/" + local + ":refs/heads/" + name),
            touchesWorkingCopy: false,
            undo: .unrecorded,
            available: { $0.canPush(branch) }
        )
    }

    /// 快速拉取：把指定的远端分支并入 HEAD；未指定时拉取 HEAD 的跟踪分支。
    func quickPull(from reference: RepositoryReference? = nil) {
        var remote: String? = nil
        var branch: String? = nil

        if let reference {
            guard let owner = history.snapshot?.remote(for: reference) else {
                reportUnavailable(RepositorySyncError.missingRemote)
                return
            }

            remote = owner.name
            branch = "refs/heads/" + reference.id.dropFirst(("refs/remotes/" + owner.name + "/").count)
        } else if headBranch?.upstreamBranch == nil {
            reportUnavailable(RepositorySyncError.missingUpstream)
            return
        }

        let settings = EngineSettings.load(from: engine.persistence)
        let rebase = settings.pullUseRebase
        let verify = settings.pullVerifySignatures

        // 没有指定时拉取 HEAD 跟踪的远端分支；跟踪的是本地分支时远端名是 “.”，记录的标题不写它
        let source = remote ?? headBranch?.upstreamRemote.flatMap { $0 == "." ? nil : $0 }
        let refspec = branch ?? headBranch?.upstreamBranch

        performGit(
            { [remote, branch] runner, output in
                try await RepositorySync(runner: runner)
                    .pull(
                        remote: remote,
                        branch: branch,
                        rebase: rebase,
                        verifySignatures: verify,
                        onOutput: output.receive
                    )
            },
            operation: .sync(.quickPull),
            progress: .syncPull,
            target: .pull(source, refspec: refspec),
            offersAutoStash: true,
            undo: .unrecorded,
            available: { session in reference.map { session.canPull(from: $0) } ?? session.canPull }
        )
    }

    /// 快速推送：把指定的本地分支（默认 HEAD）推到它的跟踪分支；没有跟踪分支时说明原因。
    func quickPush(_ reference: RepositoryReference? = nil) {
        guard
            let local = reference ?? headBranch,
            let remote = local.upstreamRemote,
            remote != ".",
            let upstream = local.upstreamBranch,
            upstream.hasPrefix("refs/heads/")
        else {
            reportUnavailable(RepositorySyncError.missingUpstream)
            return
        }

        let options = SyncPreferences.push(in: engine.persistence)

        performGit(
            { runner, output in
                _ = try await RepositorySync(runner: runner)
                    .push(
                        branch: local.name,
                        remote: remote,
                        destination: String(upstream.dropFirst("refs/heads/".count)),
                        setUpstream: false,
                        options: options,
                        onOutput: output.receive
                    )
            },
            operation: .sync(.quickPush),
            target: .push(remote, refspec: "refs/heads/" + local.name + ":" + upstream),
            touchesWorkingCopy: false,
            undo: .unrecorded,
            available: { $0.canPush(local) }
        )
    }

    /// 快速同步：HEAD 与它的跟踪分支同步；没有跟踪分支时说明原因。
    func quickSync() {
        guard
            let head = headBranch,
            let remote = head.upstreamRemote,
            remote != ".",
            let upstream = head.upstreamBranch
        else {
            reportUnavailable(RepositorySyncError.missingUpstream)
            return
        }

        let settings = EngineSettings.load(from: engine.persistence)
        var options = SyncOptions()
        options.rebase = settings.pullUseRebase
        options.verifySignatures = settings.pullVerifySignatures
        options.push = settings.pushOptions

        sync(remote: remote, branch: upstream, options: options)
    }

    /// 快速合并：把指定的分支并入 HEAD；未指定时合并 HEAD 的跟踪分支。
    func quickMerge(_ reference: RepositoryReference? = nil) {
        guard let target = reference?.id ?? headBranch?.upstream else {
            reportUnavailable(RepositorySyncError.missingUpstream)
            return
        }

        performGit(
            mergeAction(target, options: SyncPreferences.merge(in: engine.persistence)),
            operation: .sync(.quickMerge),
            progress: .merge,
            offersAutoStash: true,
            undo: .reversible,
            available: { session in reference.map { session.canMerge($0) } ?? session.canMerge }
        )
    }

    /// 快速变基：把 HEAD 变基到指定的分支上；未指定时变基到 HEAD 的跟踪分支。
    func quickRebase(onto reference: RepositoryReference? = nil) {
        guard let target = reference?.id ?? headBranch?.upstream else {
            reportUnavailable(RepositorySyncError.missingUpstream)
            return
        }

        performGit(
            { runner, output in
                try await RepositorySync(runner: runner).rebase(onto: target, onOutput: output.receive)
            },
            operation: .sync(.quickRebase),
            progress: .rebase,
            offersAutoStash: true,
            undo: .reversible,
            available: { $0.canRebase }
        )
    }

    /// 合并的写操作，快速合并与合并对话框共用。
    ///
    /// 停在待解决的冲突上时不当作失败，切到工作区；横幅与冲突文件随写操作结束后的刷新出现。
    func mergeAction(
        _ revision: String,
        options: MergeOptions
    ) -> @Sendable (GitRunner, WriteContext) async throws -> Void {
        { [weak self] runner, output in
            let outcome = try await RepositorySync(runner: runner)
                .merge(revision, options: options, onOutput: output.receive)

            guard outcome == .conflicts else {
                return
            }

            await MainActor.run {
                self?.activeView = .workingCopy
                self?.onActiveViewChange?()
            }
        }
    }

    /// 快速操作无法开始时说明原因，与写入失败使用同一个错误 sheet。
    private func reportUnavailable(_ error: RepositorySyncError) {
        onFailure?(CoreFailure(error: error, opening: false, location: repository, writing: true))
    }
}
