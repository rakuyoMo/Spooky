import Foundation
import SpookyMacAdapters

// MARK: - LocalLocationFailure Display

extension LocalLocationFailure {
    /// 本地化的原因，或 sshfs 原样的标准错误。
    var reason: String {
        PromptLocalizer.localLocationFailure(reasonKind)
    }

    /// 错误区的说明：原因与原始输出之间空一行。
    var message: String {
        output.map { reason + "\n\n" + $0 } ?? reason
    }
}

// MARK: - RepositoryMountState Display

extension RepositoryMountState {
    /// 仓库目录不能直接在 Finder 中显示的本地化提示文案。
    var unavailableReason: String? {
        unavailableIssue.map(PromptLocalizer.revealFinderIssue)
    }
}

// MARK: - ServerLocalLocation.Method Display

extension ServerLocalLocation.Method {
    /// 界面上的本地化方式名称。
    var title: String {
        switch self {
        case .automatic: AppLocalization.text("localLocation.method.automatic")
        case .smbMount: AppLocalization.text("localLocation.method.smbMount")
        case .sshfsMount: AppLocalization.text("localLocation.method.sshfsMount")
        case .chosenFolder: AppLocalization.text("localLocation.method.chosenFolder")
        }
    }
}

// MARK: - LFSTransfer Display

extension LFSTransfer {
    /// 表现层显示的传输操作名称。
    @MainActor
    var title: String {
        OperationLocalizer.title(of: operation)
    }
}

// MARK: - RepositorySession Display Helpers

extension RepositorySession {
    /// 交互式变基各动作的名称键，用作确认 sheet 的标题与文案前缀。
    static func titleKey(of action: RewriteAction) -> String {
        switch action {
        case .squash: "rewrite.squash"
        case .fixup: "rewrite.fixup"
        case .edit: "rewrite.edit"
        case .reword: "rewrite.reword"
        case .drop: "rewrite.drop"
        case .move: "rewrite.move"
        case .amend: "rewrite.amend"
        case .autosquash: "rewrite.autosquash"
        case .rebase: "rewrite.rebaseOnto"
        }
    }

    /// 工作树不能在 Finder 中显示时的本地化提示文案。
    func finderUnavailableTip(of worktree: Worktree) -> String? {
        finderUnavailableIssue(of: worktree).map(PromptLocalizer.revealFinderIssue)
    }

    /// 嵌套仓库不能在 Finder 中显示时的本地化提示文案：沿用仓库目录的不可用原因。
    func finderUnavailableTip(of nestedRepository: NestedRepository) -> String? {
        guard repository?.host != nil, location(of: nestedRepository) != nil else {
            return nil
        }

        return mounts.unavailableReason
    }

    /// 修复工作树前的目录校验失败提示；可修复时为 nil。
    func repairProblem(of worktree: Worktree, at directory: String) async -> String? {
        await repairIssue(of: worktree, at: directory).map(PromptLocalizer.worktreeRepairIssue)
    }

    /// 按选中远端的服务取 Pull Request 或 Merge Request 的文案：资源键分别以 `pr.` 与 `mr.` 开头。
    func pullRequestText(_ key: String, _ arguments: any CVarArg...) -> String {
        AppLocalization.text((usesMergeRequests ? "mr." : "pr.") + key, arguments: arguments)
    }

    /// 会改写历史的对话框头部说明：服务器仓库在说明后另起一段，写明操作在哪台服务器上执行。
    func rewriteDialogMessage(_ help: String) -> String {
        guard let host = repository?.host else {
            return help
        }

        return help + "\n\n" + AppLocalization.text("rewrite.remote", host)
    }

    /// 确认框里的多文件影响范围说明。
    func scopeDescription(_ entries: [StatusEntry]) -> String {
        PromptLocalizer.scopeDescription(entries.map(\.path))
    }
}
