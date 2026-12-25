import Foundation
import SpookyCoreBindings

// MARK: - StashEntry

/// 储藏列表中的一条记录；序号随列表增减而变化，哈希唯一确定储藏的内容。
public struct StashEntry: Sendable, Equatable, Identifiable {
    /// 选择标识：同时包含列表序号与提交哈希，用于区分同一哈希的多条储藏记录。
    public struct SelectionID: Hashable, Sendable {
        /// `stash@{N}` 中的 N，从 0 开始，与列表当前快照的序号对应。
        public let index: Int

        /// 储藏提交的完整哈希。
        public let id: String

        /// 拖放载荷中唯一标识一条储藏记录的字符串，格式为 `<序号>:<哈希>`。
        package var dragReference: String { "\(index):\(id)" }

        /// 创建储藏选择标识。
        public init(index: Int, id: String) {
            self.index = index
            self.id = id
        }
    }

    /// `stash@{N}` 中的 N，从 0 开始，取自 Git 的引用日志选择器。
    public let index: Int

    /// 储藏提交的完整哈希，长度由仓库的哈希算法决定。
    public let id: String

    /// 区分列表中同一提交哈希多条储藏的选择标识。
    public var selectionID: SelectionID { SelectionID(index: index, id: id) }

    /// 储藏提交的父提交：基准提交、暂存区，带未跟踪文件保存时还有第三个。
    public let parents: [String]

    /// 创建储藏的时间，取提交人日期。
    public let date: Date

    /// 储藏提交信息的标题行，如 `On main: 说明` 或 `WIP on main: abc1234 标题`。
    public let subject: String

    /// 按序号操作储藏时交给 Git 的引用。
    public var reference: String { "stash@{\(index)}" }

    /// 保存储藏时 HEAD 所在的提交。
    public var base: String { parents[0] }

    /// 带未跟踪文件保存时，记录这些文件的根提交。
    public var untrackedCommit: String? { parents.count > 2 ? parents[2] : nil }

    /// 保存储藏时所在的分支；分离 HEAD 时为 Git 写下的 `(no branch)`，无法识别的标题为 nil。
    public var branch: String? { Self.split(subject)?.branch }

    /// 用户写下的说明；Git 自动生成的 `WIP on …` 标题没有说明。
    public var message: String? {
        guard let parts = Self.split(subject) else {
            return subject.isEmpty ? nil : subject
        }

        return parts.isGenerated || parts.rest.isEmpty ? nil : parts.rest
    }

    /// 转换为 Rust FFI 储藏条目记录。
    package var ffiValue: FfiStashEntry {
        FfiStashEntry(
            index: UInt64(max(0, index)),
            id: id,
            parents: parents,
            dateUnix: Int64(date.timeIntervalSince1970),
            subject: subject
        )
    }

    /// 创建储藏列表条目。
    package init(index: Int, id: String, parents: [String], date: Date, subject: String) {
        self.index = index
        self.id = id
        self.parents = parents
        self.date = date
        self.subject = subject
    }

    /// 从 Rust FFI 储藏条目构造领域模型。
    package init(ffi entry: FfiStashEntry) {
        self.init(
            index: Int(entry.index),
            id: entry.id,
            parents: entry.parents,
            date: Date(timeIntervalSince1970: Double(entry.dateUnix)),
            subject: entry.subject
        )
    }

    /// 解析 `stash list -z --format=tformat:%gd%x00%H%x00%P%x00%ct%x00%s` 的输出。
    ///
    /// 每条记录 5 个字段，字段与记录都以 NUL 结束；任何一条不符合格式都拒绝整份列表，避免序号与哈希错位。
    package static func parse(_ data: Data) throws -> [Self] {
        do {
            return try stashParseList(data: data).map(Self.init(ffi:))
        } catch FfiStashError.MalformedOutput(let context) {
            throw RepositoryReadError.malformedOutput(context)
        }
    }
}

// MARK: - Private

extension StashEntry {
    /// 拆开 Git 生成的 `WIP on <分支>: …` 与 `On <分支>: <说明>`；分支名不能含冒号，第一个 `: ` 就是分界。
    private static func split(_ subject: String) -> (branch: String, rest: String, isGenerated: Bool)? {
        let generated = subject.hasPrefix("WIP on ")
        let prefix = generated ? "WIP on " : "On "

        guard subject.hasPrefix(prefix) else {
            return nil
        }

        let remainder = subject.dropFirst(prefix.count)
        guard let separator = remainder.range(of: ": ") else {
            return nil
        }

        return (
            String(remainder[..<separator.lowerBound]),
            String(remainder[separator.upperBound...]),
            generated
        )
    }
}

// MARK: - StashFileChange

/// 储藏详情中的一个文件；已跟踪文件的改动在储藏提交里，未跟踪文件在第三个父提交里。
public struct StashFileChange: Sendable, Equatable, Identifiable {
    /// 读取这个文件补丁时使用的提交。
    public let commit: String

    /// 文件的变更记录。
    public let file: CommitFileChange

    /// 文件是否随 “包含未跟踪文件” 一起保存。
    public let isUntracked: Bool

    /// 同一个储藏中路径唯一。
    public var id: String { file.path }

    /// 转换为 Rust FFI 储藏文件变更记录。
    package var ffiValue: FfiStashFileChange {
        FfiStashFileChange(
            commit: commit,
            file: file.ffiValue,
            isUntracked: isUntracked
        )
    }

    /// 构造储藏详情文件变更记录。
    package init(commit: String, file: CommitFileChange, isUntracked: Bool) {
        self.commit = commit
        self.file = file
        self.isUntracked = isUntracked
    }

    /// 从 Rust FFI 储藏文件变更记录构造领域模型。
    package init(ffi: FfiStashFileChange) {
        commit = ffi.commit
        file = CommitFileChange(ffi: ffi.file)
        isUntracked = ffi.isUntracked
    }
}
