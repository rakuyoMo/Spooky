import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HistoryCommit + FFI

extension HistoryCommit {
    /// 转换为 Rust FFI 历史提交记录。
    package var ffiValue: FfiHistoryCommit {
        FfiHistoryCommit(
            id: id,
            tree: tree,
            parents: parents,
            author: author,
            authorEmail: authorEmail,
            authorTimestamp: Int64(authorDate.timeIntervalSince1970),
            committer: committer,
            committerEmail: committerEmail,
            commitTimestamp: Int64(commitDate.timeIntervalSince1970),
            message: message
        )
    }

    /// 从 Rust FFI 历史提交记录构造领域模型。
    package init(ffi commit: FfiHistoryCommit) {
        self.init(
            id: commit.id,
            tree: commit.tree,
            parents: commit.parents,
            author: commit.author,
            authorEmail: commit.authorEmail,
            authorDate: Date(timeIntervalSince1970: Double(commit.authorTimestamp)),
            committer: commit.committer,
            committerEmail: commit.committerEmail,
            commitDate: Date(timeIntervalSince1970: Double(commit.commitTimestamp)),
            message: commit.message
        )
    }
}

// MARK: - PickOptions + FFI

extension PickOptions {
    /// 转换为 Rust FFI 反转与摘取选项记录。
    package var ffiValue: FfiPickOptions {
        FfiPickOptions(
            commit: commit,
            mainline: mainline.map(UInt32.init),
            fastForward: fastForward
        )
    }
}

// MARK: - ResetMode + FFI

extension ResetMode {
    /// 转换为 Rust FFI 重置模式枚举。
    package var ffiValue: FfiResetMode {
        switch self {
        case .soft:
            .soft

        case .mixed:
            .mixed

        case .hard:
            .hard
        }
    }
}

// MARK: - CheckoutTarget + FFI

extension CheckoutTarget {
    /// 从 Rust FFI 检出去向构造领域模型。
    package init(ffi target: FfiCheckoutTarget) {
        switch target {
        case .branch(let reference):
            self = .branch(reference)

        case .detached(let commit):
            self = .detached(commit)
        }
    }
}

// MARK: - RewriteImpact + FFI

extension RewriteImpact {
    /// 从 Rust FFI 改写影响范围记录构造领域模型。
    package init(ffi impact: FfiRewriteImpact) {
        self.init(
            commits: impact.commits.map(HistoryCommit.init(ffi:)),
            pushed: Set(impact.pushed),
            merged: Set(impact.merged)
        )
    }
}

// MARK: - MovePosition + FFI

extension MovePosition {
    /// 转换为 Rust FFI 移动目标位置枚举。
    package var ffiValue: FfiMovePosition {
        switch self {
        case .above:
            .above

        case .below:
            .below
        }
    }

    /// 从 Rust FFI 移动目标位置枚举构造领域模型。
    package init(ffi position: FfiMovePosition) {
        switch position {
        case .above:
            self = .above

        case .below:
            self = .below
        }
    }
}

// MARK: - RewriteAction + FFI

extension RewriteAction {
    /// 转换为 Rust FFI 交互式变基动作枚举。
    package var ffiValue: FfiRewriteAction {
        switch self {
        case .squash(let selected, let into):
            .squash(selected: selected, into: into)

        case .fixup(let selected, let into):
            .fixup(selected: selected, into: into)

        case .edit(let commit):
            .edit(commit: commit)

        case .reword(let commit, let message):
            .reword(commit: commit, message: message)

        case .drop(let selected):
            .drop(selected: selected)

        case .move(let selected, let target, let position):
            .move(selected: selected, target: target, position: position.ffiValue)

        case .amend(let commit):
            .amend(commit: commit)

        case .autosquash:
            .autosquash

        case .rebase(let selected, let onto):
            .rebase(selected: selected, onto: onto)
        }
    }

    /// 从 Rust FFI 交互式变基动作枚举构造领域模型。
    package init(ffi action: FfiRewriteAction) {
        switch action {
        case .squash(let selected, let into):
            self = .squash(selected, into: into)

        case .fixup(let selected, let into):
            self = .fixup(selected, into: into)

        case .edit(let commit):
            self = .edit(commit)

        case .reword(let commit, let message):
            self = .reword(commit, message: message)

        case .drop(let selected):
            self = .drop(selected)

        case .move(let selected, let target, let position):
            self = .move(selected, to: target, position: MovePosition(ffi: position))

        case .amend(let commit):
            self = .amend(commit)

        case .autosquash:
            self = .autosquash

        case .rebase(let selected, let onto):
            self = .rebase(selected, onto: onto)
        }
    }
}

// MARK: - RebaseInstruction + FFI

extension RebaseInstruction.Command {
    /// 转换为 Rust FFI todo 指令命令字枚举。
    package var ffiValue: FfiRebaseInstructionCommand {
        switch self {
        case .pick:
            .pick

        case .squash:
            .squash

        case .fixup:
            .fixup

        case .edit:
            .edit

        case .reword:
            .reword

        case .drop:
            .drop
        }
    }

    /// 从 Rust FFI todo 指令命令字枚举构造领域模型。
    package init(ffi command: FfiRebaseInstructionCommand) {
        switch command {
        case .pick:
            self = .pick

        case .squash:
            self = .squash

        case .fixup:
            self = .fixup

        case .edit:
            self = .edit

        case .reword:
            self = .reword

        case .drop:
            self = .drop
        }
    }
}

extension RebaseInstruction {
    /// 转换为 Rust FFI 单条 todo 指令记录。
    package var ffiValue: FfiRebaseInstruction {
        FfiRebaseInstruction(
            command: command.ffiValue,
            commit: commit,
            subject: subject
        )
    }

    /// 从 Rust FFI 单条 todo 指令记录构造领域模型。
    package init(ffi instruction: FfiRebaseInstruction) {
        self.init(
            command: Command(ffi: instruction.command),
            commit: instruction.commit,
            subject: instruction.subject
        )
    }
}

// MARK: - RewritePlan + FFI

extension RewritePlan {
    /// 转换为 Rust FFI 交互式变基计划记录。
    package var ffiValue: FfiRewritePlan {
        FfiRewritePlan(
            action: action.ffiValue,
            head: head,
            base: base,
            onto: onto,
            commits: commits.map(\.ffiValue),
            instructions: instructions.map(\.ffiValue),
            pushed: pushed.sorted(),
            merged: merged.sorted()
        )
    }

    /// 从 Rust FFI 交互式变基计划记录构造领域模型。
    package init(ffi plan: FfiRewritePlan) {
        self.init(
            action: RewriteAction(ffi: plan.action),
            head: plan.head,
            base: plan.base,
            onto: plan.onto,
            commits: plan.commits.map(HistoryCommit.init(ffi:)),
            instructions: plan.instructions.map(RebaseInstruction.init(ffi:)),
            pushed: Set(plan.pushed),
            merged: Set(plan.merged)
        )
    }
}
