import Foundation
import SpookyMacAdapters

// MARK: - RewriteRequest

/// 改写操作需要用户填写或确认的内容，由仓库窗口以 sheet 呈现。
enum RewriteRequest {
    /// 反转所选提交。
    case revert([String])

    /// 摘取所选提交。
    case cherryPick([String])

    /// 重置 HEAD，预填所选版本。
    case reset(String?)

    /// 检出版本，预填所选版本。
    case checkout(String?)

    /// 变基到别处；所选提交为空时把当前分支从当前基点移到新基点，否则只移动所选提交。
    case rebaseOnto([String])

    /// 确认交互式变基的计划。
    case confirm(RewritePlan)

    /// 编辑提交信息后改写。
    case reword(RewritePlan)
}

// MARK: - Availability

extension RepositorySession {
    /// 反转、摘取、重置与改写历史需要 HEAD 已有提交，且没有进行中的操作。
    var canRewrite: Bool {
        canWrite && status?.branch.oid != nil && context?.operation == nil
    }

    /// 检出版本只要求没有进行中的操作。
    var canCheckoutRevision: Bool {
        canWrite && context?.operation == nil
    }

    /// 版本组合框的候选：当前分支在前，其后是本地分支、远端分支与标签。
    var revisionCandidates: [String] {
        Self.revisionCandidates(in: history.snapshot?.references ?? [], currentBranch: status?.branch.head)
    }

    /// 版本组合框的候选：当前分支在前，其后依次是本地分支、远端分支与标签，不含符号引用。
    ///
    /// - Parameters:
    ///   - references: 按完整名称排序的引用快照。
    ///   - currentBranch: 当前分支名，分离 HEAD 时为 nil。
    static func revisionCandidates(in references: [RepositoryReference], currentBranch: String?) -> [String] {
        let candidates = references.filter { $0.symbolicTarget == nil }
        let current = currentBranch.map { "refs/heads/" + $0 }

        // 同名的分支与标签各占一项，按引用的完整名称认出当前分支
        let ordered = candidates.filter { $0.id == current } + candidates.filter { $0.id != current }

        return ordered.map(\.name)
    }

    /// 检出所选提交：在检出版本的条件之外，所选提交就是 HEAD 时不可用。
    ///
    /// - Parameter id: 所选提交的完整哈希。
    func canCheckout(commit id: String) -> Bool {
        canCheckoutRevision && status?.branch.oid != id
    }

    /// 把 HEAD 重置到所选提交：在改写的条件之外，所选提交就是 HEAD 时不可用。
    ///
    /// - Parameter id: 所选提交的完整哈希。
    func canReset(to id: String) -> Bool {
        canRewrite && status?.branch.oid != id
    }
}

// MARK: - Requests

extension RepositorySession {
    /// 请求反转若干提交，先呈现选项对话框。
    func requestRevert(_ commits: [String]) {
        guard canRewrite, !commits.isEmpty else { return }

        onRewriteRequest?(.revert(listOrdered(commits)))
    }

    /// 请求摘取若干提交，先呈现选项对话框。
    func requestCherryPick(_ commits: [String]) {
        guard canRewrite, !commits.isEmpty else { return }

        onRewriteRequest?(.cherryPick(listOrdered(commits)))
    }

    /// 请求把 HEAD 重置到某个版本；版本为 nil 时由对话框填写。
    func requestReset(to revision: String? = nil) {
        guard canRewrite else { return }

        onRewriteRequest?(.reset(revision))
    }

    /// 请求检出任意版本；版本为 nil 时由对话框填写。
    func requestCheckout(_ revision: String? = nil) {
        guard canCheckoutRevision else { return }

        onRewriteRequest?(.checkout(revision))
    }

    /// 请求变基到别处；给出提交时只移动这些提交。
    func requestRebaseOnto(_ commits: [String] = []) {
        guard canRewrite else { return }

        onRewriteRequest?(.rebaseOnto(listOrdered(commits)))
    }

    /// 先计划交互式变基的动作，再请求确认；改信息的动作改为呈现编辑 sheet，计划失败时报告原因。
    ///
    /// 动作按提交哈希指定，如 `.squash([a, b], into: nil)`、`.move([a], to: b, position: .above)`。
    func requestRewrite(_ action: RewriteAction) {
        guard canRewrite, let runner else { return }

        let request = generation

        Task { [weak self] in
            do {
                let plan = try await RepositoryRewrite(runner: runner).plan(action)
                guard let self, generation == request else { return }

                switch action {
                case .reword:
                    onRewriteRequest?(.reword(plan))

                case .amend:
                    amend(plan)

                default:
                    onRewriteRequest?(.confirm(plan))
                }
            } catch {
                guard let self, generation == request else { return }

                onFailure?(CoreFailure(error: error, opening: false, location: repository))
            }
        }
    }

    /// 请求编辑某个提交的信息：编辑 sheet 预填它原来的信息。
    func requestReword(_ commit: String) {
        requestRewrite(.reword(commit, message: ""))
    }
}

// MARK: - Execution

extension RepositorySession {
    /// 反转提交，从新到旧依次反转；被本地改动挡住时询问是否先储藏。
    ///
    /// - Returns: 是否已开始执行。
    @discardableResult
    func revert(_ commits: [String], options: PickOptions) -> Bool {
        let commits = listOrdered(commits)

        return performGit(
            { runner, output in
                try await RepositoryRewrite(runner: runner).revert(commits, options: options, onOutput: output.receive)
            },
            operation: .rewrite(.revert),
            offersAutoStash: true,
            undo: .reversible,
            available: { $0.canRewrite }
        )
    }

    /// 摘取提交，从旧到新依次应用；被本地改动挡住时询问是否先储藏。
    @discardableResult
    func cherryPick(_ commits: [String], options: PickOptions) -> Bool {
        let commits = Array(listOrdered(commits).reversed())

        return performGit(
            { runner, output in
                try await RepositoryRewrite(runner: runner).cherryPick(commits, options: options, onOutput: output.receive)
            },
            operation: .rewrite(.cherryPick),
            offersAutoStash: true,
            undo: .reversible,
            available: { $0.canRewrite }
        )
    }

    /// 把 HEAD 重置到指定版本；撤销时工作区有改动先询问是否储藏。
    @discardableResult
    func reset(to revision: String, mode: ResetMode) -> Bool {
        performGit(
            { runner, _ in try await RepositoryRewrite(runner: runner).reset(to: revision, mode: mode) },
            operation: .rewrite(.reset),
            progress: .reset,
            undo: .reversibleAskingToStash,
            available: { $0.canReset(to: revision) }
        )
    }

    /// 检出任意版本；有本地修改时先询问是否储藏。
    @discardableResult
    func checkout(revision: String) -> Bool {
        performCheckout(
            { runner, _ in try await RepositoryRewrite(runner: runner).checkout(revision: revision) },
            operation: .rewrite(.checkout),
            progress: .checkoutRevision(revision),
            available: { $0.canCheckoutRevision }
        )
    }

    /// 把当前分支从当前基点移到新基点；被本地改动挡住时询问是否先储藏。
    @discardableResult
    func rebase(onto newBase: String, from currentBase: String, skipHooks: Bool) -> Bool {
        performGit(
            { runner, output in
                try await RepositoryRewrite(runner: runner)
                    .rebase(onto: newBase, from: currentBase, skipHooks: skipHooks, onOutput: output.receive)
            },
            operation: .rewrite(.rebaseOnto),
            progress: .rebase,
            offersAutoStash: true,
            undo: .reversible,
            available: { $0.canRewrite }
        )
    }

    /// 执行已确认的交互式变基计划；改信息与压缩完成后，历史按新哈希选中改过的提交。
    ///
    /// 修补旧提交在开始前已按本地改动询问过是否储藏，被本地改动挡住时只报告 Git 的原始错误，不再询问。
    ///
    /// - Parameter skipHooks: 跳过 pre-rebase 钩子。
    @discardableResult
    func perform(_ plan: RewritePlan, skipHooks: Bool = false) -> Bool {
        let amends = if case .amend = plan.action { true } else { false }

        return performGit(
            { [weak self] runner, output in
                let rewrite = RepositoryRewrite(runner: runner)
                try await rewrite.perform(plan, skipHooks: skipHooks, onOutput: output.receive)

                // 写操作结束后的刷新保留这个选中
                if let rewritten = try? await rewrite.rewrittenCommit(of: plan) {
                    await MainActor.run { self?.history.selectedIDs = [rewritten] }
                }
            },
            operation: Self.operationDescriptor(for: plan.action),
            progress: .rebase,
            offersAutoStash: !amends,
            undo: .reversible,
            available: { $0.canRewrite }
        )
    }

    /// 修补旧提交：不经确认，直接停到目标的 edit 步；有本地改动时先询问是否储藏，储藏的改动不自动恢复。
    ///
    /// - Returns: 是否已开始执行或已转为询问。
    @discardableResult
    func amend(_ plan: RewritePlan) -> Bool {
        guard !isWorkingCopyClean else {
            return perform(plan)
        }

        guard let onStashRequest else {
            return false
        }

        let request = AutoStashRequest(
            operation: Self.operationDescriptor(for: plan.action),
            progress: .rebase,
            error: nil,
            action: { runner, output in
                try await RepositoryRewrite(runner: runner).perform(plan, onOutput: output.receive)
            },
            undo: .reversible,
            keepsStash: true
        )

        onStashRequest(.autoStash(request))
        return true
    }

    /// 改写提交信息：编辑后的信息先按提交区的规则处理注释行与折行，再执行。
    func reword(_ plan: RewritePlan, subject: String, body: String) {
        let request = generation

        guard
            let expectedHead = status?.branch.oid,
            expectedHead == plan.head
        else {
            if let repository {
                reportWriteFailure(
                    WorkingCopyError.staleSnapshot,
                    cancelled: false,
                    operation: .rewrite(.reword),
                    note: nil,
                    branch: status?.branch,
                    in: repository
                )
            }

            return
        }

        prepareCommitMessage(CommitMessage.text(subject: subject, body: body)) { [weak self] message in
            guard let self, generation == request else { return }

            // 注释弹窗挂起期间 HEAD 缺失、漂移或偏离计划基线时拒绝发起改写并要求重新核对。
            guard
                let currentHead = status?.branch.oid,
                currentHead == expectedHead,
                currentHead == plan.head
            else {
                if let repository {
                    reportWriteFailure(
                        WorkingCopyError.staleSnapshot,
                        cancelled: false,
                        operation: .rewrite(.reword),
                        note: nil,
                        branch: status?.branch,
                        in: repository
                    )
                }

                return
            }

            perform(plan.rewording(message))
        }
    }
}

// MARK: - Descriptors

extension RepositorySession {
    /// 交互式变基各动作对应的结构化操作描述符。
    static func operationDescriptor(for action: RewriteAction) -> OperationDescriptor {
        switch action {
        case .squash: .rewrite(.squash)
        case .fixup: .rewrite(.fixup)
        case .edit: .rewrite(.edit)
        case .reword: .rewrite(.reword)
        case .drop: .rewrite(.drop)
        case .move: .rewrite(.move)
        case .amend: .rewrite(.amend)
        case .autosquash: .rewrite(.autosquash)
        case .rebase: .rewrite(.rebaseOnto)
        }
    }
}

// MARK: - Private

extension RepositorySession {
    /// 按历史列表的顺序（从新到旧）排列提交；列表里还没有的提交保持原来的先后，排在最后。
    private func listOrdered(_ commits: [String]) -> [String] {
        let positions = Dictionary(
            history.commits.enumerated().map { ($0.element.id, $0.offset) },
            uniquingKeysWith: { first, _ in first }
        )

        return commits.enumerated()
            .sorted { (positions[$0.element] ?? .max, $0.offset) < (positions[$1.element] ?? .max, $1.offset) }
            .map(\.element)
    }
}
