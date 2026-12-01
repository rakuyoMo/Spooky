import Foundation

// MARK: - RewriteError

/// 改写操作在执行前或执行中发现、Git 自己不会报告的问题。
public enum RewriteError: Error, Sendable {
    /// Git 给出的提交序列与计划时读到的不一致：分支在这期间被其它操作改变，变基没有开始；结果是 Git 的原始输出。
    case sequenceChanged(GitCommandResult?)

    /// 要改写的范围里有合并提交；交互式变基重放时会把它们拍平。
    case mergeCommitsInRange

    /// 所选提交不在当前 HEAD 的历史里，或不在同一条线上。
    case notInHead

    /// 根提交没有父提交，不能撤回到工作区编辑。
    case rootCommit

    /// 没有带 `fixup!`、`squash!` 或 `amend!` 标记、并能找到目标的提交。
    case nothingToAutosquash

    /// 所选动作缺少必要的提交，或目标与所选提交重合。
    case invalidSelection
}

// MARK: - PickOptions

/// 反转与摘取的选项。
public struct PickOptions: Sendable, Equatable {
    /// 直接提交；关闭时只把改动写进工作区与暂存区（`--no-commit`）。
    public var commit = true

    /// 合并提交的主线父提交序号，从 1 开始；不涉及合并提交时为 nil。
    public var mainline: Int? = nil

    /// 能快进时直接快进（`--ff`），只对直接提交的摘取有效。
    public var fastForward = false

    /// 默认直接提交、不指定主线、不快进。
    public init() { }
}

// MARK: - ResetMode

/// 重置 HEAD 的三档：决定暂存区与工作区是否跟着回到目标版本。
public enum ResetMode: String, Sendable, CaseIterable {
    /// 只移动 HEAD，被撤下的提交的改动留在暂存区。
    case soft

    /// 移动 HEAD 并重置暂存区，改动留在工作区。
    case mixed

    /// 移动 HEAD 并让暂存区、工作区都回到目标版本，未提交的改动会被丢弃。
    case hard
}

// MARK: - CheckoutTarget

/// 检出版本的去向：切换到本地分支，或让 HEAD 分离在某个提交上。
public enum CheckoutTarget: Sendable, Equatable {
    /// 本地分支的完整引用名。
    case branch(String)

    /// 分离 HEAD 所在的提交。
    case detached(String)
}

// MARK: - RewriteImpact

/// 改写前的影响范围：会被改写的提交，以及其中已推送到上游或已并入其它分支的提交。
public struct RewriteImpact: Sendable {
    /// 会被改写的提交，从新到旧。
    public let commits: [HistoryCommit]

    /// 已在上游分支中的提交。
    public let pushed: Set<String>

    /// 已并入其它分支的提交。
    public let merged: Set<String>

    /// 创建改写影响范围。
    package init(commits: [HistoryCommit], pushed: Set<String>, merged: Set<String>) {
        self.commits = commits
        self.pushed = pushed
        self.merged = merged
    }
}

// MARK: - RewriteAction

/// 交互式变基的一个动作；提交都用完整哈希指定，列表按调用方给的顺序，计划时按历史顺序重排。
public enum RewriteAction: Sendable, Equatable {
    /// 把若干提交压进目标；目标为 nil 时压进所选提交里最旧的一个，至少选两个。信息合并保留。
    case squash([String], into: String?)

    /// 同压缩，但只保留目标的提交信息。
    case fixup([String], into: String?)

    /// 停在这个提交上，把它的改动撤回到工作区，提交后再继续。
    case edit(String)

    /// 改写这个提交的信息；信息已按提交区的规则整理好。
    case reword(String, message: String)

    /// 删除若干提交。
    case drop([String])

    /// 把若干提交移到目标旁边，保持它们之间的先后。
    case move([String], to: String, position: MovePosition)

    /// 停在这个提交的 edit 步供修补：HEAD 分离到它，索引与工作区保持原样，修补后再继续。
    case amend(String)

    /// 按 `fixup!`、`squash!`、`amend!` 标记把提交并进各自的目标。
    case autosquash

    /// 只把所选提交重放到新基点之上，同一段里没选中的提交从当前分支上去掉。
    case rebase([String], onto: String)
}

// MARK: - MovePosition

/// 移动提交时落在目标的哪一侧。
public enum MovePosition: Sendable, Equatable {
    /// 历史列表中目标的上方，即比目标更新。
    case above

    /// 历史列表中目标的下方，即比目标更旧。
    case below
}

// MARK: - RebaseInstruction

/// 交互式变基 todo 里的一条指令。
public struct RebaseInstruction: Sendable, Equatable {
    /// 指令的命令字。
    public enum Command: String, Sendable {
        /// 原样重放。
        case pick

        /// 并进上一条，合并两者的信息。
        case squash

        /// 并进上一条，只保留上一条的信息。
        case fixup

        /// 重放后停下等待修改。
        case edit

        /// 重放后改写信息。
        case reword

        /// 不再重放。
        case drop
    }

    /// 命令字。
    public let command: Command

    /// 处理的提交。
    public let commit: String

    /// 提交标题，写在 todo 行尾，进行中横幅从 Git 记录的已完成指令里读回它。
    public let subject: String

    /// todo 文件中的一行。
    package var line: String {
        "\(command.rawValue) \(commit) # \(subject)"
    }

    /// 创建一条交互式变基指令。
    package init(command: Command, commit: String, subject: String) {
        self.command = command
        self.commit = commit
        self.subject = subject
    }
}

// MARK: - ContainingReference

/// 包含某个提交的分支。
package struct ContainingReference: Equatable, Sendable {
    /// 完整引用名。
    package let name: String

    /// 上游的完整引用名；没有上游时为空。
    package let upstream: String

    /// 是否是指向别的引用的符号引用，如远端的 HEAD。
    package let isSymbolic: Bool

    /// 是否是当前检出的分支。
    package let isHead: Bool

    /// 创建包含指定提交的分支记录。
    package init(name: String, upstream: String, isSymbolic: Bool, isHead: Bool) {
        self.name = name
        self.upstream = upstream
        self.isSymbolic = isSymbolic
        self.isHead = isHead
    }
}

// MARK: - RewritePlan

/// 交互式变基执行前的计划：会被改写的范围、事先算好的 todo 与风险提示，确认界面据此列出影响范围。
public struct RewritePlan: Sendable {
    /// 交互式变基中止时，序列编辑器写到标准错误的标记。
    package static let sequenceChangedMarker = "spooky-rewrite: commit sequence changed"

    /// 计划的动作。
    public let action: RewriteAction

    /// 计划时 HEAD 所在的提交。
    public let head: String

    /// 变基的上游，即范围里最旧提交的父提交；范围从根提交开始时为 nil。
    public let base: String?

    /// 只重放所选提交时的新基点。
    public let onto: String?

    /// 会被改写的提交，从旧到新；Git 生成的 todo 必须与它一致。
    public let commits: [HistoryCommit]

    /// 换掉 Git 生成的 todo 的指令；Autosquash 由 Git 自己排列，为空。
    public let instructions: [RebaseInstruction]

    /// 范围里已经在上游分支中的提交。
    public let pushed: Set<String>

    /// 范围里已经并入其它分支的提交。
    public let merged: Set<String>

    /// 创建交互式变基计划。
    package init(
        action: RewriteAction,
        head: String,
        base: String?,
        onto: String?,
        commits: [HistoryCommit],
        instructions: [RebaseInstruction],
        pushed: Set<String>,
        merged: Set<String>
    ) {
        self.action = action
        self.head = head
        self.base = base
        self.onto = onto
        self.commits = commits
        self.instructions = instructions
        self.pushed = pushed
        self.merged = merged
    }

    /// 是否是序列编辑器发现提交序列被改变而中止的失败。
    package static func isSequenceChange(_ result: GitCommandResult) -> Bool {
        String(decoding: result.standardError, as: UTF8.self).contains(sequenceChangedMarker)
    }

    /// 改信息的计划换成编辑后的新信息；范围与 todo 不随信息变化，其它动作原样返回。
    public func rewording(_ message: String) -> Self {
        guard case .reword(let commit, _) = action else {
            return self
        }

        return Self(
            action: .reword(commit, message: message),
            head: head,
            base: base,
            onto: onto,
            commits: commits,
            instructions: instructions,
            pushed: pushed,
            merged: merged
        )
    }

    /// 根据脚本构建器端口生成交互式变基的完整 Git 参数，不依赖特定宿主的 shell 语法。
    package func rebaseArguments(
        skipHooks: Bool,
        editorBuilder: any GitEditorScriptBuilder
    ) -> [String] {
        let autosquash = action == .autosquash
        let message: String? =
            if case .reword(_, let text) = action {
                text
            } else {
                nil
            }

        let editor = editorBuilder.messageEditor(for: message)
        let sequence = editorBuilder.sequenceEditor(
            expected: commits.map(\.id),
            instructions: instructions,
            ordered: !autosquash,
            marker: Self.sequenceChangedMarker
        )

        var arguments = [
            "-c", "core.trustctime=false",
            "-c", "core.commentChar=#",
            "-c", "rebase.updateRefs=false",
            "-c", "rebase.rebaseMerges=false",
            "-c", "sequence.editor=" + sequence,
            "-c", "core.editor=" + editor,
        ]

        // 新信息已按提交区的规则处理过注释行，只整理空白
        if case .reword = action { arguments += ["-c", "commit.cleanup=whitespace"] }

        arguments += [
            "rebase", "--interactive",
            autosquash ? "--autosquash" : "--no-autosquash",
            "--no-autostash",
        ]

        if skipHooks { arguments.append("--no-verify") }

        if let onto { arguments += ["--onto", onto] }

        arguments.append(base ?? "--root")
        return arguments
    }
}
