import Foundation
import SpookyMacAdapters
import SpookyServices
import Synchronization

// MARK: - Structured Commands

extension RepositorySession {
    /// 执行界面提交的结构化写操作命令，统一维护入口可用性、活动记录与撤销策略。
    ///
    /// - Parameters:
    ///   - command: 结构化仓库命令。
    ///   - onSuccess: 命令执行成功后的可选回调。
    /// - Returns: 命令是否已开始执行、已入队或已转为储藏询问。
    @discardableResult
    func perform(_ command: RepositoryCommand, onSuccess: (@MainActor () -> Void)? = nil) -> Bool {
        switch command {
        case .createBranch(let creation):
            performCreateBranch(creation)

        case .fetch(let fetch):
            performFetch(fetch)

        case .svn(let operation, let remote, let plan):
            performSVN(operation, on: remote, plan: plan)

        case .pull(let pull):
            performPull(pull)

        case .push(let push):
            performPush(push)

        case .publishBranch(let publish):
            performPublishBranch(publish)

        case .merge(let merge):
            performMerge(merge)

        case .rebase(let target, let skipHooks):
            performRebase(onto: target, skipHooks: skipHooks)

        case .pushRevision(let revision, let remote, let destination, let skipHooks):
            performPushRevision(revision, to: destination, on: remote, skipHooks: skipHooks)

        case .createTag, .publishTag, .deleteTags:
            performTagCommand(command)

        case .renameLocalBranch,
             .renameRemoteBranch,
             .renameRemote,
             .deleteRemoteBranches,
             .removeRemotes,
             .addRemoteRefspec,
             .replaceRemoteRefspec,
             .setRemoteURL:
            performReferenceAndRemoteCommand(command, onSuccess: onSuccess)

        case .setRepositoryDescription, .applyIdentity, .setLocalConfig, .setSigningKey:
            performSettingsCommand(command)
        }
    }
}

// MARK: - Branch & Sync Commands

extension RepositorySession {
    /// 执行新建或跟踪分支；勾选检出时先创建再检出并各自记录撤销步。
    private func performCreateBranch(_ creation: RepositoryCommand.BranchCreation) -> Bool {
        let operation: OperationDescriptor = creation.isTrackingRemote ? .branch(.track) : .branch(.create)

        let action: @Sendable (GitRunner, WriteContext) async throws -> Void = { runner, context in
            let references = RepositoryReferences(runner: runner)

            guard creation.checkout else {
                try await references.create(
                    name: creation.name,
                    startingAt: creation.startingAt,
                    track: creation.track,
                    checkout: false,
                    pinned: creation.pinned,
                    parent: creation.parent
                )

                return
            }

            // 分两步时检出失败的说明写明已创建、未检出
            try await references.createThenCheckOut(
                name: creation.name,
                startingAt: creation.startingAt,
                track: creation.track,
                pinned: creation.pinned,
                parent: creation.parent
            ) { runner in
                await context.steps?.mark(.branch(.create), runner: runner)
            }

            context.steps?.rename(.rewrite(.checkout))
        }

        if creation.checkout {
            return performCheckout(
                action,
                operation: operation,
                progress: .checkoutBranch(creation.name),
                offersAutoStash: false,
                undo: .reversible,
                available: { $0.canCreateBranchFromReference }
            )
        }

        return performGit(
            action,
            operation: operation,
            touchesWorkingCopy: false,
            undo: .reversible,
            available: { $0.canCreateBranchFromReference }
        )
    }

    /// 执行获取远端更新。
    private func performFetch(_ fetch: RepositoryCommand.Fetch) -> Bool {
        let fetching = fetchingRemote()
        let meta = RepositoryCommand.fetch(fetch).executionMeta

        return performGit(
            { runner, output in
                _ = try await RepositorySync(runner: runner).fetch(
                    remote: fetch.remote,
                    prune: fetch.prune,
                    allTags: fetch.allTags,
                    submodules: fetch.submodules,
                    onRemote: { fetching($0, output) },
                    onOutput: output.receive
                )
            },
            operation: .sync(.fetch),
            target: meta.activityTarget,
            touchesWorkingCopy: meta.touchesWorkingCopy,
            undo: .unrecorded,
            available: { $0.canFetch }
        )
    }

    /// 执行拉取远端分支。
    private func performPull(_ pull: RepositoryCommand.Pull) -> Bool {
        let meta = RepositoryCommand.pull(pull).executionMeta

        return performGit(
            { runner, output in
                try await RepositorySync(runner: runner).pull(
                    remote: pull.remote,
                    branch: pull.branch,
                    rebase: pull.rebase,
                    verifySignatures: pull.verifySignatures,
                    skipHooks: pull.skipHooks,
                    onOutput: output.receive
                )
            },
            operation: .sync(.pull),
            progress: .syncPull,
            target: meta.activityTarget,
            offersAutoStash: true,
            touchesWorkingCopy: meta.touchesWorkingCopy,
            undo: .unrecorded,
            available: { $0.canPull }
        )
    }

    /// 执行推送本地分支。
    private func performPush(_ push: RepositoryCommand.Push) -> Bool {
        let meta = RepositoryCommand.push(push).executionMeta

        return performGit(
            { runner, output in
                _ = try await RepositorySync(runner: runner).push(
                    branch: push.branch,
                    remote: push.remote,
                    destination: push.destination,
                    setUpstream: false,
                    options: push.options,
                    lease: push.lease,
                    onOutput: output.receive
                )
            },
            operation: .sync(.push),
            target: meta.activityTarget,
            touchesWorkingCopy: meta.touchesWorkingCopy,
            undo: .unrecorded,
            available: { $0.canPush }
        )
    }

    /// 执行发布本地分支。
    private func performPublishBranch(_ publish: RepositoryCommand.PublishBranch) -> Bool {
        var options = PushOptions()
        options.skipHooks = publish.skipHooks
        let pushOptions = options
        let meta = RepositoryCommand.publishBranch(publish).executionMeta

        return performGit(
            { runner, output in
                _ = try await RepositorySync(runner: runner).push(
                    branch: publish.branch,
                    remote: publish.remote,
                    destination: publish.destination,
                    setUpstream: publish.setUpstream,
                    options: pushOptions,
                    lease: nil,
                    onOutput: output.receive
                )
            },
            operation: .sync(.publishBranch),
            target: meta.activityTarget,
            touchesWorkingCopy: meta.touchesWorkingCopy,
            undo: .publishingBranch(
                publish.branch,
                to: publish.remote,
                as: publish.destination,
                setsUpstream: publish.setUpstream
            ),
            available: { $0.canPublish }
        )
    }

    /// 执行合并版本。
    private func performMerge(_ merge: RepositoryCommand.Merge) -> Bool {
        let action = mergeAction(merge.revision, options: merge.options)

        return performGit(
            action,
            operation: .sync(.merge),
            progress: .merge,
            offersAutoStash: true,
            touchesWorkingCopy: true,
            undo: .reversible,
            available: { $0.canMerge }
        )
    }

    /// 将当前分支变基到指定引用；被本地改动挡住时按设置询问先储藏。
    private func performRebase(onto target: String, skipHooks: Bool) -> Bool {
        performGit(
            { runner, output in
                try await RepositorySync(runner: runner)
                    .rebase(onto: target, skipHooks: skipHooks, onOutput: output.receive)
            },
            operation: .sync(.rebaseHead),
            progress: .rebase,
            offersAutoStash: true,
            undo: .reversible,
            available: { $0.canRebase }
        )
    }

    /// 将指定版本推送到远端目标引用。
    private func performPushRevision(
        _ revision: String,
        to destination: String,
        on remote: String,
        skipHooks: Bool
    ) -> Bool {
        let meta = RepositoryCommand.pushRevision(
            revision: revision,
            remote: remote,
            destination: destination,
            skipHooks: skipHooks
        )
        .executionMeta

        return performGit(
            { runner, output in
                _ = try await RepositorySync(runner: runner).push(
                    revision: revision,
                    remote: remote,
                    to: destination,
                    skipHooks: skipHooks,
                    onOutput: output.receive
                )
            },
            operation: .sync(.pushRevision),
            target: meta.activityTarget,
            touchesWorkingCopy: meta.touchesWorkingCopy,
            undo: .unrecorded,
            available: { $0.canPushRevision }
        )
    }
}

// MARK: - Tag, Reference & Settings Commands

extension RepositorySession {
    /// 执行标签的新建、发布与删除命令。
    private func performTagCommand(_ command: RepositoryCommand) -> Bool {
        let meta = command.executionMeta

        switch command {
        case .createTag(let name, let revision, let message, let sign, let signingKey):
            return performGit(
                { runner, _ in
                    try await RepositoryTags(runner: runner).create(
                        name: name,
                        revision: revision,
                        message: message,
                        sign: sign,
                        signingKey: signingKey
                    )
                },
                operation: .tag(.create),
                touchesWorkingCopy: meta.touchesWorkingCopy,
                undo: .reversible,
                available: { $0.canCreateTag }
            )

        case .publishTag(let name, let remote, let skipHooks):
            return performGit(
                { runner, output in
                    try await RepositoryTags(runner: runner)
                        .publish(name, to: remote, skipHooks: skipHooks, onOutput: output.receive)
                },
                operation: .tag(.publish),
                target: meta.activityTarget,
                touchesWorkingCopy: meta.touchesWorkingCopy,
                undo: .publishingTag(name, to: remote),
                available: { $0.canPublishTag }
            )

        case .deleteTags(let names, let remote):
            return performGit(
                { runner, output in
                    let tags = RepositoryTags(runner: runner)
                    try await tags.delete(names)

                    if let remote {
                        try await tags.deleteRemote(names, on: remote, onOutput: output.receive)
                    }
                },
                operation: names.count == 1 ? .tag(.delete) : .tag(.deleteMultiple),
                target: meta.activityTarget,
                touchesWorkingCopy: meta.touchesWorkingCopy,
                undo: remote == nil ? .reversible : .irreversible
            )

        default:
            return false
        }
    }

    /// 执行分支重命名与远端管理命令。
    private func performReferenceAndRemoteCommand(
        _ command: RepositoryCommand,
        onSuccess: (@MainActor () -> Void)?
    ) -> Bool {
        let meta = command.executionMeta

        switch command {
        case .renameLocalBranch(let referenceID, let name):
            return performGit(
                { runner, _ in try await RepositoryReferences(runner: runner).rename(referenceID, to: name) },
                operation: .branch(.rename),
                touchesWorkingCopy: meta.touchesWorkingCopy,
                undo: .reversible
            )

        case .renameRemoteBranch(let branch, let remote, let name):
            return performGit(
                { runner, output in
                    try await RepositoryReferences(runner: runner)
                        .renameRemoteBranch(branch, on: remote, to: name, onOutput: output.receive)
                },
                operation: .branch(.renameRemote),
                target: meta.activityTarget,
                touchesWorkingCopy: meta.touchesWorkingCopy,
                undo: .renamingRemoteBranch(branch, on: remote, to: name)
            )

        case .renameRemote(let remote, let name):
            return performGit(
                { runner, _ in try await RepositoryRemotes(runner: runner).rename(remote, to: name) },
                operation: .remote(.rename),
                touchesWorkingCopy: meta.touchesWorkingCopy,
                undo: .renamingRemote(remote, to: name),
                success: { [weak self] in
                    if self?.selectedRemote == remote { self?.selectedRemote = name }
                }
            )

        case .deleteRemoteBranches(let items):
            return performDeleteRemoteBranches(items)

        case .removeRemotes(let names):
            return performRemoveRemotes(names)

        case .addRemoteRefspec(let value, let remote, let push):
            return performGit(
                { runner, _ in try await RepositoryRemotes(runner: runner).addRefspec(value, to: remote, push: push) },
                operation: push ? .remote(.addPushRefspec) : .remote(.addFetchRefspec),
                touchesWorkingCopy: meta.touchesWorkingCopy,
                undo: .changingRemote(remote)
            )

        case .replaceRemoteRefspec(let original, let value, let remote, let push):
            return performGit(
                { runner, _ in
                    try await RepositoryRemotes(runner: runner)
                        .replaceRefspec(original, with: value, in: remote, push: push)
                },
                operation: push ? .remote(.editPushRefspec) : .remote(.editFetchRefspec),
                touchesWorkingCopy: meta.touchesWorkingCopy,
                undo: .changingRemote(remote)
            )

        case .setRemoteURL(let value, let remote, let push):
            return performGit(
                { runner, output in
                    try await RepositoryRemotes(runner: runner)
                        .setURL(value, of: remote, push: push, onOutput: output.receive)
                },
                operation: push ? .remote(.editPushURL) : .remote(.editFetchURL),
                touchesWorkingCopy: meta.touchesWorkingCopy,
                undo: .changingRemote(remote),
                success: onSuccess
            )

        default:
            return false
        }
    }

    /// 按所属远端分组后逐个远端推送删除分支。
    private func performDeleteRemoteBranches(_ items: [RepositoryReference]) -> Bool {
        let groups = Dictionary(grouping: items.compactMap(remoteParts(of:)), by: \.remote)
            .mapValues { $0.map { "refs/heads/" + $0.branch } }

        return performGit(
            { runner, output in
                for (remote, branches) in groups.sorted(by: { $0.key < $1.key }) {
                    try await RepositoryReferences(runner: runner)
                        .deleteRemoteBranches(branches, on: remote, onOutput: output.receive)
                }
            },
            operation: items.count == 1 ? .branch(.deleteRemote) : .branch(.deleteRemoteMultiple),
            target: .push(groups.count == 1 ? groups.keys.first : nil),
            touchesWorkingCopy: false,
            available: { $0.canDeleteRemoteBranches(items) }
        )
    }

    /// 批量移除远端，并在当前选中远端被删时自动切换到相邻远端或历史视图。
    private func performRemoveRemotes(_ names: [String]) -> Bool {
        let order = history.snapshot?.remotes.map(\.name) ?? []

        return performGit(
            { runner, _ in
                for name in names {
                    try await RepositoryRemotes(runner: runner).remove(name)
                }
            },
            operation: names.count == 1 ? .remote(.remove) : .remote(.removeMultiple),
            touchesWorkingCopy: false,
            undo: .removingRemotes(names),
            success: { [weak self] in
                guard let self, let selected = selectedRemote, names.contains(selected) else {
                    return
                }

                // 删掉了选中的远端：选中同一分组里的下一个远端，没有时选上一个，一个都不剩时回到历史
                if let neighbor = Self.neighborRemote(of: selected, removing: names, in: order) {
                    selectedRemote = neighbor
                } else {
                    activeView = .history
                    onActiveViewChange?()
                }
            }
        )
    }

    /// 执行仓库设置页的配置、描述与提交人身份写入命令。
    private func performSettingsCommand(_ command: RepositoryCommand) -> Bool {
        switch command {
        case .setRepositoryDescription(let text):
            performGit(
                { runner, _ in try await runner.setRepositoryDescription(text) },
                operation: .settings(.write),
                touchesWorkingCopy: false
            )

        case .applyIdentity(let name, let email):
            performGit(
                { runner, _ in
                    try await WorkingCopyOperations(runner: runner)
                        .applyIdentity(name: name, email: email, signingKey: nil)
                },
                operation: .settings(.write),
                touchesWorkingCopy: false
            )

        case .setLocalConfig(let key, let value):
            performGit(
                { runner, _ in try await runner.setLocalConfig(key, to: value) },
                operation: .settings(.write),
                touchesWorkingCopy: false
            )

        case .setSigningKey(let key):
            performGit(
                { runner, _ in
                    try await runner.setLocalConfig(Self.signingKeyConfigEntries(for: key))
                },
                operation: .settings(.write),
                touchesWorkingCopy: false
            )

        default:
            false
        }
    }

    /// 经仓库写队列以单事务写入 `user.signingkey` 与 `gpg.format`，并等待真实落盘或撤回 / 失败结局。
    ///
    /// - Parameters:
    ///   - key: 要写入的签名密钥标识。
    ///   - expectedRepository: 打开新建对话框时冻结的目标仓库位置。
    /// - Returns: 真实写回处置结果；仅实际写入落盘且目标仓库未切换时返回 `.applied`。
    func applySigningKey(
        _ key: String,
        expectedRepository: RepositoryLocation
    ) async -> CreateGPGKeyDialog.FormState.ApplyResult {
        guard repository == expectedRepository else {
            return .notApplied(reason: .repositoryChanged, canRetry: false)
        }

        guard canWrite, !Task.isCancelled else {
            return .notApplied(reason: .repositoryNotWritable, canRetry: true)
        }

        let state = SigningKeyApplyWaiter()
        let entries = Self.signingKeyConfigEntries(for: key)
        let expectedGeneration = generation

        return await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                enqueueSigningKeyApply(
                    entries: entries,
                    expectedRepository: expectedRepository,
                    expectedGeneration: expectedGeneration,
                    state: state,
                    continuation: continuation
                )
            }
        } onCancel: {
            state.markCancelledAndCancelRunningTask()

            Task { @MainActor in
                state.finishCancellationOnMainActor()
            }
        }
    }

    /// 将签名密钥单事务写入提交至仓库写队列，并把 `registered`、`started`、`withdrawn` 与 `completion` 绑定到单次续体等待器。
    private func enqueueSigningKeyApply(
        entries: [(key: String, value: String?)],
        expectedRepository: RepositoryLocation,
        expectedGeneration: Int,
        state: SigningKeyApplyWaiter,
        continuation: CheckedContinuation<CreateGPGKeyDialog.FormState.ApplyResult, Never>
    ) {
        if state.isCancelled || Task.isCancelled {
            continuation.resume(returning: .notApplied(reason: .repositoryNotWritable, canRetry: true))
            return
        }

        state.continuation = continuation

        let resolveFailure: @MainActor () -> Void = { [weak self] in
            let result: CreateGPGKeyDialog.FormState.ApplyResult =
                if let self, repository == expectedRepository, generation == expectedGeneration {
                    .notApplied(reason: .repositoryNotWritable, canRetry: true)
                } else {
                    .notApplied(reason: .repositoryChanged, canRetry: false)
                }

            state.resolve(result)
        }

        let resolveWithdrawn: @MainActor (WriteQueueReason) -> Void = { reason in
            if reason == .closed {
                state.resolve(.notApplied(reason: .repositoryChanged, canRetry: false))
            } else {
                resolveFailure()
            }
        }

        let accepted = performGit(
            { runner, _ in try await runner.setLocalConfig(entries) },
            operation: .settings(.write),
            touchesWorkingCopy: false,
            available: { session in
                !state.isCancelled
                    && session.repository == expectedRepository
                    && session.generation == expectedGeneration
            },
            withdrawn: resolveWithdrawn,
            registered: { [weak self] write in state.attach(write: write, session: self) },
            started: { [weak self] in state.markStarted(task: self?.writeTask) },
            completion: { succeeded in
                if succeeded {
                    state.resolve(.applied)
                } else {
                    resolveFailure()
                }
            }
        )

        if !accepted {
            resolveFailure()
        }
    }
}

// MARK: - SigningKeyApplyWaiter

/// 单次签名密钥写入等待状态：在 `onCancel` 同步取消在途 `writeTask` 并在主线程撤回队列项，确保挂起续体恰好恢复一次。
private final class SigningKeyApplyWaiter: Sendable {
    /// 供 `onCancel` 跨线程同步读写的取消标记与在途写任务句柄。
    private struct CancelState: Sendable {
        /// 调用方任务是否已取消。
        var isCancelled = false

        /// 已开始执行的底层 `writeTask`，供 `onCancel` 同步取消。
        var runningTask: Task<Void, Never>? = nil
    }

    /// 保护取消标记与在途 `writeTask` 的互斥锁。
    private let cancelState = Mutex(CancelState())

    /// 已登记到队列中的对应写操作，用于在排队期主动移出队列。
    @MainActor
    private var write: RepositoryWrite? = nil

    /// 持有该写操作的会话弱引用。
    @MainActor
    private weak var session: RepositorySession? = nil

    /// 该写操作是否已经进入执行阶段（进入后必经 `completion` 收尾唤醒续体）。
    @MainActor
    private var hasStarted = false

    /// 挂起中的异步续体，唤醒一次后立即置空。
    @MainActor
    var continuation: CheckedContinuation<CreateGPGKeyDialog.FormState.ApplyResult, Never>? = nil

    /// 调用方任务是否已取消，供排队轮到时的可用性检查立即感知。
    var isCancelled: Bool {
        cancelState.withLock { $0.isCancelled }
    }

    /// 绑定已接受的队列写操作与所属会话。
    @MainActor
    func attach(write: RepositoryWrite, session: RepositorySession?) {
        self.write = write
        self.session = session
    }

    /// 记录写操作已启动并登记其 `writeTask`；若登记前已取消则立即同步取消该任务。
    @MainActor
    func markStarted(task: Task<Void, Never>?) {
        hasStarted = true

        guard let task else {
            return
        }

        let shouldCancelNow = cancelState.withLock { state -> Bool in
            state.runningTask = task
            return state.isCancelled
        }

        if shouldCancelNow {
            task.cancel()
        }
    }

    /// 在 `onCancel` 触发时同步置位取消并立即取消已在途的 `writeTask`。
    func markCancelledAndCancelRunningTask() {
        let taskToCancel = cancelState.withLock { state -> Task<Void, Never>? in
            state.isCancelled = true
            return state.runningTask
        }

        taskToCancel?.cancel()
    }

    /// 在主线程撤回仍在排队的写入或保底取消执行中的写任务；尚未启动执行时直接恢复挂起续体。
    @MainActor
    func finishCancellationOnMainActor() {
        if let write, let session {
            self.write = nil
            session.cancelWrite(write)
        }

        if !hasStarted {
            resolve(.notApplied(reason: .repositoryNotWritable, canRetry: true))
        }
    }

    /// 幂等唤醒挂起中的续体并清空已持有句柄。
    @MainActor
    func resolve(_ result: CreateGPGKeyDialog.FormState.ApplyResult) {
        guard let pending = continuation else {
            return
        }

        continuation = nil
        write = nil
        cancelState.withLock { $0.runningTask = nil }
        pending.resume(returning: result)
    }
}

// MARK: - Helpers

extension RepositorySession {
    /// 生成写入或清除仓库本地签名密钥（含自动推导签名格式）的事务配置项。
    private static func signingKeyConfigEntries(for key: String?) -> [(key: String, value: String?)] {
        if let key {
            [
                (RepositorySettings.Key.signingKey, key),
                (RepositorySettings.Key.signingFormat, SigningFormat(key: key).rawValue),
            ]
        } else {
            [(RepositorySettings.Key.signingKey, nil)]
        }
    }

    /// 删掉一组远端后接替选中的远端：优先取删除前顺序中之后第一个保留项，没有时取之前最近的一项。
    static func neighborRemote(of selected: String, removing removed: [String], in order: [String]) -> String? {
        guard let index = order.firstIndex(of: selected) else {
            return nil
        }

        let remaining = { (name: String) in !removed.contains(name) }

        return order[(index + 1)...].first(where: remaining)
            ?? order[..<index].last(where: remaining)
    }
}
