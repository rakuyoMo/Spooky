import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - OperationStepKind

/// 序列中当前一步的动作，决定进度说明用 “应用” “编辑” 还是 “反转”。
public enum OperationStepKind: String, Sendable {
    /// 重放一个提交：变基的 pick、摘取。
    case applying

    /// 变基停在 edit 指令上。
    case editing

    /// 反转一个提交。
    case reverting

    /// 从 Rust FFI 步骤动作枚举构造模型。
    package init(ffi kind: FfiOperationStepKind) {
        switch kind {
        case .applying:
            self = .applying

        case .editing:
            self = .editing

        case .reverting:
            self = .reverting
        }
    }
}

// MARK: - OperationProgress

/// 进行中操作的两侧、序列进度与已解决的冲突，全部取自 Git 的状态文件与索引。
public struct OperationProgress: Sendable, Equatable {
    /// 判断与横幅字段需要的状态文件，路径相对仓库的 Git 目录。
    package static let stateFiles = [
        "MERGE_HEAD", "SQUASH_MSG", "CHERRY_PICK_HEAD", "REVERT_HEAD", "MERGE_MSG", "REBASE_HEAD",
        "rebase-merge/head-name", "rebase-merge/onto", "rebase-merge/orig-head",
        "rebase-merge/msgnum", "rebase-merge/end", "rebase-merge/done", "rebase-merge/amend",
        "rebase-merge/stopped-sha", "rebase-merge/message", "rebase-merge/message-squash", "rebase-merge/message-fixup",
        "rebase-apply/head-name", "rebase-apply/onto", "rebase-apply/orig-head",
        "rebase-apply/next", "rebase-apply/last", "rebase-apply/final-commit",
        "sequencer/todo", "sequencer/head",
    ]

    /// 进行中的操作。
    public let state: RepositoryOperationState

    /// 我方提交：合并、摘取与反转是当前 HEAD，变基是被变基到的 onto。
    public let ours: String?

    /// 对方提交：合并是 MERGE_HEAD，摘取与反转是正在处理的提交，变基是原分支的 orig-head；压缩合并没有对方。
    public let theirs: String?

    /// 正在变基的分支的完整引用名；在分离 HEAD 上变基时为 nil。
    public let branch: String?

    /// 当前一步的序号，从 1 开始；单个提交的操作为 nil。
    public let step: Int?

    /// 总步数；单个提交的操作为 nil。
    public let stepCount: Int?

    /// 当前一步的动作。
    public let stepKind: OperationStepKind?

    /// 当前一步处理的提交标题。
    public let stepSubject: String?

    /// 操作是否为序列，收尾时继续处理后面的步骤。
    public let isSequence: Bool

    /// 这次操作中已经标记解决的冲突文件，来自索引的 resolve-undo 记录。
    public let resolvedPaths: Set<String>

    /// 交互式变基按 edit 指令停下时正在修改的提交。
    public let editedCommit: String?

    /// 停下时正在修改的提交的第一个父提交。
    public let editedParent: String?

    /// 交互式变基尚未开始。
    public let isPendingInteractive: Bool

    /// 变基这一步正在应用的提交，取自 REBASE_HEAD。
    public let rebaseHead: String?

    /// 交互式变基按 edit 指令停在这一步，等待修改后继续。
    public var stopsForEdit: Bool {
        editedCommit != nil
    }

    /// 冲突里对方版本（stage 3）所在的提交。
    public var theirsCommit: String? {
        state == .rebase ? rebaseHead : theirs
    }

    /// 从 Rust FFI 进行中操作进度记录构造模型。
    package init(ffi progress: FfiOperationProgress) {
        state = RepositoryOperationState(ffi: progress.state)
        ours = progress.ours
        theirs = progress.theirs
        branch = progress.branch
        step = progress.step.map(Int.init)
        stepCount = progress.stepCount.map(Int.init)
        stepKind = progress.stepKind.map(OperationStepKind.init(ffi:))
        stepSubject = progress.stepSubject
        isSequence = progress.isSequence
        resolvedPaths = Set(progress.resolvedPaths)
        editedCommit = progress.editedCommit
        editedParent = progress.editedParent
        isPendingInteractive = progress.isPendingInteractive
        rebaseHead = progress.rebaseHead
    }

    /// 由状态文件快照判断进行中的操作。
    package init?(files: [String: String], head: String?) {
        let entries = files.map { FfiStateFileEntry(name: $0.key, content: Data($0.value.utf8)) }

        guard let progress = workingCopyOperationProgressFromFiles(files: entries, head: head) else {
            return nil
        }

        self.init(ffi: progress)
    }
}

// MARK: - State Files

extension WorkingCopyOperations {
    /// 读取 Git 目录中的状态文件：一次定位并批量读取，返回存在的文件名与按 UTF-8 解码的内容。
    package func stateFiles(_ names: [String]) async throws -> [String: String] {
        let entries = try await withWorkingCopyFFI { token in
            try await workingCopyStateFiles(
                runner: runner.ffi,
                names: names,
                cancelToken: token
            )
        }

        return Dictionary(
            uniqueKeysWithValues: entries.compactMap { entry in
                entry.content.map { (entry.name, String(decoding: $0, as: UTF8.self)) }
            }
        )
    }
}
