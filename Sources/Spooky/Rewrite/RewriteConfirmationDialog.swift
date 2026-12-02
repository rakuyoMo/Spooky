import SpookyMacAdapters
import SwiftUI

// MARK: - RewriteConfirmationDialog

/// 交互式变基执行前的确认：说明动作，列出会被改写的提交与它们的去向，提交已共享时给出警告。
struct RewriteConfirmationDialog: View {
    /// 发起动作的窗口会话。
    let session: RepositorySession

    /// 待确认的计划。
    let plan: RewritePlan

    /// 关闭对话框。
    let close: () -> Void

    /// 警告、影响范围与 Reflog 的说明占满内容区的宽度；服务器仓库在问题后写明在哪台服务器上执行。
    var body: some View {
        RepositoryDialogLayout(
            session: session,
            title: AppLocalization.text(RepositorySession.titleKey(of: plan.action)),
            message: session.rewriteDialogMessage(question),
            submitTitle: AppLocalization.text(submitKey),
            error: "",
            isValid: true,
            cancel: close,
            submit: perform
        ) {
            RewriteImpactView(plan: plan, notes: notes)
        }
    }
}

// MARK: - Layout

extension RewriteConfirmationDialog {
    /// 主按钮的资源键：压缩按并入的提交数写 Squash Revision 或 Squash Revisions，其余是动作自己的按钮。
    private var submitKey: String {
        guard case .squash = plan.action else {
            return RepositorySession.titleKey(of: plan.action) + ".button"
        }

        return foldedInstructions.folded.count == 1 ? "rewrite.squash.submit.one" : "rewrite.squash.submit"
    }

    /// 确认的问题：压缩写出被并入与目标提交的短哈希，并入修正写出它们的标题，其余写出提交数或目标提交的标题。
    private var question: String {
        let key = RepositorySession.titleKey(of: plan.action) + ".confirm"
        switch plan.action {
        case .squash, .fixup:
            let (folded, into) = foldedInstructions
            let squashes = if case .squash = plan.action { true } else { false }
            let name = { (instruction: RebaseInstruction) in
                squashes ? String(instruction.commit.prefix(8)) : instruction.subject
            }

            if folded.count == 1, let only = folded.first {
                return AppLocalization.text(key + ".one", name(only), into.map(name) ?? "")
            }

            return AppLocalization.text(key, folded.count, into.map(name) ?? "")

        case .edit(let commit):
            return AppLocalization.text(key, subject(of: commit))

        case .amend:
            preconditionFailure("修补旧提交不经确认，直接开始")

        case .reword:
            return AppLocalization.text("rewrite.reword.help")

        case .drop(let commits), .move(let commits, _, _), .rebase(let commits, _):
            if commits.count == 1, let only = commits.first {
                return AppLocalization.text(key + ".one", subject(of: only))
            }

            return AppLocalization.text(key, commits.count)

        case .autosquash:
            return AppLocalization.text(key)
        }
    }

    /// 每个提交的去向说明，按提交哈希。
    private var notes: [String: String] {
        switch plan.action {
        case .move(let commits, _, _):
            return Dictionary(commits.map { ($0, AppLocalization.text("rewrite.note.move")) }, uniquingKeysWith: { $1 })

        default:
            let keys: [RebaseInstruction.Command: String] = [
                .drop: "rewrite.note.drop", .squash: "rewrite.note.squash", .fixup: "rewrite.note.fixup",
                .edit: "rewrite.note.edit",
            ]

            return Dictionary(
                plan.instructions.compactMap { line in keys[line.command].map { (line.commit, AppLocalization.text($0)) } },
                uniquingKeysWith: { $1 }
            )
        }
    }

    /// 压缩与并入修正里被并入的几行，以及它们并入的目标；被并入的提交紧跟在目标之后。
    private var foldedInstructions: (folded: [RebaseInstruction], into: RebaseInstruction?) {
        let folded = plan.instructions.filter { [.squash, .fixup].contains($0.command) }
        let index = plan.instructions.firstIndex { [.squash, .fixup].contains($0.command) } ?? 0

        return (folded, index > 0 ? plan.instructions[index - 1] : nil)
    }

    /// 范围里某个提交的标题。
    private func subject(of commit: String) -> String {
        plan.commits.first { $0.id == commit }?.subject ?? String(commit.prefix(8))
    }

    /// 执行计划；仓库暂不可写时对话框保持打开。
    private func perform() {
        if session.perform(plan) { close() }
    }
}

// MARK: - RewriteImpactView

/// 改写的影响范围：已共享的警告、会被改写的提交数与列表，以及可从 Reflog 找回的说明。
struct RewriteImpactView: View {
    /// 计划。
    let plan: RewritePlan

    /// 每个提交的去向说明，按提交哈希。
    var notes: [String: String] = [:]

    /// 自上而下：警告、计数、列表与说明。
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            RewriteWarnings(pushed: !plan.pushed.isEmpty, merged: !plan.merged.isEmpty)

            Text(AppLocalization.text("rewrite.affected", plan.commits.count))

            CommitSummaryList(
                rows: plan.commits.reversed().map {
                    CommitSummaryList.Row(
                        id: $0.id,
                        subject: $0.subject,
                        note: notes[$0.id] ?? "",
                        isShared: plan.pushed.contains($0.id) || plan.merged.contains($0.id)
                    )
                }
            )

            Text(AppLocalization.text("rewrite.reflog"))
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
        }
    }
}
