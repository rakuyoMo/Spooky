import SpookyMacAdapters

// MARK: - SVN

extension RepositorySession {
    /// 关闭仓库时停止查询并清除侧边栏里的 SVN 状态。
    func resetSVN() {
        svnReadTask?.cancel()
        svnPlanTask?.cancel()
        svnReadTask = nil
        svnPlanTask = nil
        svnRemotes = []
        pendingSVNRemote = nil
        _ = engineHandle.applySVNRemotes(requestGeneration: generation, remotes: [], pendingRemote: nil)
        bumpEngineRevision()
    }

    /// Git 远端的分支入口不能操作 git-svn 独立维护的跟踪引用。
    func isSVNTrackingReference(_ reference: String) -> Bool {
        _ = engineStateRevision
        return engineHandle.isSVNTrackingReference(reference)
    }

    /// 从本机仓库刷新 SVN 配置与中断发布标记；换仓库后丢弃旧结果。
    func loadSVNRemotes(in repository: RepositoryLocation) {
        svnReadTask?.cancel()
        guard repository.host == nil, let runner else { return }

        let request = generation
        let handle = engineHandle
        let operations = WorkingCopyOperations(runner: runner)
        let nonInteractiveRunner = runner.allowingInteraction(false)

        svnReadTask = Task { [weak self] in
            let updated = try? await operations.withWorkingCopyFFI { token in
                await handle.loadSVNRemotes(runner: nonInteractiveRunner.ffi, cancelToken: token)
            }

            guard let self, request == generation, !Task.isCancelled else { return }

            if updated ?? false {
                syncSVNRemotesFromEngine()
            }
        }
    }

    /// 窗口与写队列共用的可用性规则。实际工作区与发布范围在执行时重新读取。
    func canUseSVN(_ operation: SVNOperation, on remote: String) -> Bool {
        _ = engineStateRevision
        _ = repository
        _ = connectionState
        return engineHandle.canUseSVN(operation, remote: remote)
    }

    /// 先查 git-svn 会实际发布到的位置，再由窗口呈现确认框。
    func confirmSVNPublish(to remote: String) {
        guard canUseSVN(.publish, on: remote), let repository, let runner else { return }

        svnPlanTask?.cancel()
        let request = generation
        let service = RepositorySVN(runner: runner)
        svnPlanTask = Task { [weak self] in
            do {
                let plan = try await service.planPublish(to: remote)
                guard let self, request == generation, !Task.isCancelled else { return }

                onConfirm?(ConfirmationRequest(prompt: .publishSVN(url: plan.url, count: plan.count)) { [weak self] in
                    guard let self, request == generation else { return }
                    perform(.svn(.publish, remote: remote, plan: plan))
                })
            } catch {
                guard let self, request == generation, !Task.isCancelled else { return }
                onFailure?(CoreFailure(error: error, opening: false, location: repository))
            }
        }
    }

    /// 在共用写队列中运行同步，Activity 只记录结构化核对结果。
    func performSVN(_ operation: SVNOperation, on remote: String, plan: SVNPublishPlan?) -> Bool {
        guard canUseSVN(operation, on: remote) else { return false }

        let changesWorktree = operation == .update || operation == .publish
        let transfer: ActivityTransfer =
            switch operation {
            case .fetch, .verify: .fetch
            case .update: .pull
            case .publish: .push
            }

        return performGit(
            { runner, context in
                let service = RepositorySVN(runner: runner)
                let report: @Sendable (SVNPublishResult) -> Void = { result in
                    context.send(.note(
                        .svnVerification(revisions: result.revisions, remaining: result.remaining),
                        trailingNewline: true
                    ))
                }

                switch operation {
                case .fetch:
                    try await service.fetch(remote)

                case .update:
                    try await service.update(remote)

                case .publish:
                    guard let plan else { throw SVNFailure.target }
                    try await service.publish(plan, onVerification: report)

                case .verify:
                    let result = try await service.verifyPublish(on: remote)
                    report(result)
                    if result.remaining == nil { throw SVNFailure.pending }
                }
            },
            operation: .svn(operation),
            progress: changesWorktree ? .svn(operation) : nil,
            target: ActivityTarget(transfer: transfer, remote: "SVN · " + remote, refspec: nil),
            touchesWorkingCopy: changesWorktree,
            undo: operation == .publish ? .irreversible : .unrecorded,
            available: { $0.canUseSVN(operation, on: remote) }
        )
    }
}
