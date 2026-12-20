import Foundation

// MARK: - RepositoryUndoError

/// 记录或恢复仓库状态时的拒绝原因；Git 本身的失败仍以 ``GitError`` 抛出。
public enum RepositoryUndoError: Error, Sendable, Equatable {
    /// 合并、变基、摘取或反转正在进行。
    case operationInProgress

    /// 索引里有未解决的冲突，写不出树。
    case unresolvedConflicts

    /// 操作移进废纸篓的项已不在废纸篓里、位置不明，或原位置已被占用，不能移回。
    case trashedItemsUnavailable

    /// 仓库现状已不是记录时的状态。
    case repositoryChanged

    /// 未跟踪文件会被覆盖，或要恢复的未跟踪文件找不回内容。
    case untrackedFiles

    /// 标为 assume-unchanged 的文件有看不到的本地改动，或仓库用了 skip-worktree。
    case hiddenChanges
}

// MARK: - StashRecord

/// 储藏列表里的一项，恢复储藏列表时按原说明重新登记。
public struct StashRecord: Sendable, Equatable {
    /// 储藏提交的完整哈希。
    public let id: String

    /// 储藏在引用日志里的说明，即 `stash list` 显示的那一句。
    public let message: String

    /// 带未跟踪文件保存时的第三个父提交；没有时为 nil。
    public let untracked: String?

    /// 创建储藏记录。
    package init(id: String, message: String, untracked: String?) {
        self.id = id
        self.message = message
        self.untracked = untracked
    }
}

// MARK: - BranchSetting

/// 仓库配置里 `branch.<名称>` 段的一项：上游、合并方式，以及置顶、归档与父分支。
public struct BranchSetting: Sendable, Equatable {
    /// 段所属的分支名。
    public let branch: String

    /// 完整的配置键，如 `branch.main.remote`。
    public let key: String

    /// 配置值；只写键不写值时为 nil。
    public let value: String?

    /// 创建分支配置项。
    package init(branch: String, key: String, value: String?) {
        self.branch = branch
        self.key = key
        self.value = value
    }
}

// MARK: - RepositoryState

/// 撤销与重做比较、恢复的仓库状态：分支与标签、HEAD、分支的配置段、储藏列表、索引与工作区。
///
/// 工作区只记已跟踪文件的内容（`stash create` 写出的树）；未跟踪文件只记路径，内容不进快照。
public struct RepositoryState: Sendable, Equatable {
    /// HEAD 指向的分支的完整引用名；分离 HEAD 时为 nil。
    public let headBranch: String?

    /// HEAD 所在的提交；未出生分支为 nil。
    public let head: String?

    /// `refs/heads` 与 `refs/tags` 下的引用指向的对象；附注标签是标签对象本身。
    public let references: [String: String]

    /// 同一组引用剥离附注标签后的目标，与界面的引用快照比较时使用。
    public let peeledReferences: [String: String]

    /// 仓库配置里各分支段的全部项：按分支名排列，同一分支的项按配置文件中的顺序。
    public let branchSettings: [BranchSetting]

    /// 储藏列表，从新到旧。
    public let stashes: [StashRecord]

    /// 索引写成的树。
    public let index: String

    /// 已跟踪文件在工作区里的内容写成的树；工作区与索引一致时与 ``index`` 相同。
    public let worktree: String

    /// 同一时刻的文件状态，未跟踪文件逐个列出。
    public let entries: [StatusEntry]

    /// 未跟踪文件的路径。
    public var untracked: [String] {
        entries.filter { $0.kind == .untracked }.map(\.path)
    }

    /// 创建仓库状态快照。
    package init(
        headBranch: String?,
        head: String?,
        references: [String: String],
        peeledReferences: [String: String],
        branchSettings: [BranchSetting],
        stashes: [StashRecord],
        index: String,
        worktree: String,
        entries: [StatusEntry]
    ) {
        self.headBranch = headBranch
        self.head = head
        self.references = references
        self.peeledReferences = peeledReferences
        self.branchSettings = branchSettings
        self.stashes = stashes
        self.index = index
        self.worktree = worktree
        self.entries = entries
    }

    /// 用界面已经读到的结果粗略比较：HEAD、文件状态、分支与标签、储藏都一致才返回 true。
    ///
    /// 一致不代表文件内容相同，恢复前仍要完整核对；参数为 nil 的部分不参与比较。
    ///
    /// - Parameters:
    ///   - status: 最近一次读取的工作区状态；整个未跟踪的目录可以是一个以 “/” 结尾的条目。
    ///   - references: 分支与标签剥离附注标签后的目标，以完整引用名为键。
    ///   - stashes: 储藏提交的哈希，从新到旧。
    public func resembles(
        status: WorkingCopyStatus,
        references: [String: String]?,
        stashes: [String]?
    ) -> Bool {
        let headBranch = status.branch.head.map { "refs/heads/" + $0 }

        guard
            headBranch == self.headBranch,
            status.branch.oid == head,
            Self.listedEntries(status.entries, match: entries)
        else { return false }

        if let references, references != peeledReferences {
            return false
        }

        if let stashes, stashes != self.stashes.map(\.id) {
            return false
        }

        return true
    }
}

// MARK: - Private

extension RepositoryState {
    /// 界面读到的条目与记下的条目是否一致：界面把整个未跟踪的目录记成一个以 “/” 结尾的条目，记下的状态逐个列出其中的文件。
    ///
    /// 未跟踪以外的条目逐一相同；每个记下的未跟踪文件都落在界面的某个未跟踪条目里，界面的每个未跟踪条目也都对应着记下的文件。
    private static func listedEntries(_ listed: [StatusEntry], match recorded: [StatusEntry]) -> Bool {
        let isUntracked = { (entry: StatusEntry) in entry.kind == .untracked }

        guard listed.filter({ !isUntracked($0) }) == recorded.filter({ !isUntracked($0) }) else {
            return false
        }

        let listedPaths = Set(listed.filter(isUntracked).map(\.path))
        var covered: Set<String> = []

        for file in recorded where isUntracked(file) {
            guard let path = coveringPath(of: file.path, in: listedPaths) else { return false }

            covered.insert(path)
        }

        return covered == listedPaths
    }

    /// 界面上覆盖这个未跟踪文件的条目：文件自身，或它某一级上层目录的条目；嵌套的仓库两边都是同一个目录条目。
    private static func coveringPath(of path: String, in listed: Set<String>) -> String? {
        if listed.contains(path) {
            return path
        }

        // 由浅到深逐级取上层目录，目录条目以 “/” 结尾
        var index = path.startIndex

        while let slash = path[index...].firstIndex(of: "/") {
            let directory = String(path[...slash])

            if listed.contains(directory) {
                return directory
            }

            index = path.index(after: slash)
        }

        return nil
    }
}
