import Foundation
import SpookyCoreBindings

// MARK: - WorkingCopyStatus

/// 工作区状态：当前分支的信息，加上所有有变化的文件
public struct WorkingCopyStatus: Sendable, Equatable {
    /// 当前分支
    public var branch: BranchStatus

    /// 有变化的文件，顺序与 git 的输出一致
    public var entries: [StatusEntry]

    /// 创建从 Git 原始字段得到的值，也供使用固定数据的测试。
    package init(
        branch: BranchStatus,
        entries: [StatusEntry]
    ) {
        self.branch = branch
        self.entries = entries
    }
}

// MARK: - BranchStatus

/// `git status --branch` 给出的分支信息
public struct BranchStatus: Sendable, Equatable {
    /// 当前分支名；分离 HEAD 时为 nil
    public var head: String?

    /// HEAD 指向的提交；仓库还没有任何提交时为 nil
    public var oid: String?

    /// 上游分支，如 `origin/main`；没有设置上游时为 nil
    public var upstream: String?

    /// 领先上游的提交数
    public var ahead = 0

    /// 落后上游的提交数
    public var behind = 0

    /// 构造当前分支的快照，没有上游时增减数为零。
    package init(head: String? = nil, oid: String? = nil, upstream: String? = nil, ahead: Int = 0, behind: Int = 0) {
        self.head = head
        self.oid = oid
        self.upstream = upstream
        self.ahead = ahead
        self.behind = behind
    }
}

// MARK: - FileChange

/// 文件的一种变化：暂存区相对 HEAD，或工作区相对暂存区
public enum FileChange: Character, Sendable {
    case modified = "M"
    case typeChanged = "T"
    case added = "A"
    case deleted = "D"
    case renamed = "R"
    case copied = "C"
    case unmerged = "U"
}

// MARK: - StatusEntry

/// 一个有变化的文件
public struct StatusEntry: Sendable, Equatable {
    /// 条目的类别
    public enum Kind: Sendable, Hashable {
        /// 已跟踪的文件，包括重命名与复制
        case tracked

        /// 处于合并冲突中的文件
        case conflicted

        /// 未跟踪的文件
        case untracked

        /// 被忽略的文件
        case ignored

        /// 暂存区与工作区都没有变化的已跟踪文件；git status 不列出，由索引清单补出
        case unchanged
    }

    /// 条目的类别
    public var kind: Kind

    /// 文件路径，相对仓库根目录
    public var path: String

    /// 重命名或复制之前的路径
    public var originalPath: String?

    /// 暂存区里的变化；没有变化时为 nil
    public var staged: FileChange?

    /// 工作区里尚未暂存的变化；没有变化时为 nil
    public var unstaged: FileChange?

    /// 冲突文件在索引中的三方版本；不是冲突时为 nil
    public var conflict: ConflictStages? = nil

    /// 创建条目；解析 git status 时使用，界面也据此补出 git status 不列出的未改动与被忽略文件
    public init(
        kind: Kind,
        path: String,
        originalPath: String? = nil,
        staged: FileChange? = nil,
        unstaged: FileChange? = nil,
        conflict: ConflictStages? = nil
    ) {
        self.kind = kind
        self.path = path
        self.originalPath = originalPath
        self.staged = staged
        self.unstaged = unstaged
        self.conflict = conflict
    }
}

// MARK: - StatusParseError

/// git status 的输出不符合 porcelain v2 格式
public struct StatusParseError: Error, Sendable, Equatable {
    /// 无法解析的那条记录
    public let record: String

    /// 保留解析失败的原始状态记录。
    package init(record: String) {
        self.record = record
    }
}

extension WorkingCopyStatus {
    /// 一条完整的原始状态记录；重命名的第二个 NUL 路径属于同一记录。
    package struct Record {
        /// 包括末尾 NUL 的原始字节，模式、对象哈希与分数不经重组。
        package let raw: Data

        /// 分支头没有文件条目，其余记录保留已有严格解析结果。
        package let entry: StatusEntry?
    }

    /// 解析 `git status --porcelain=v2 -z --branch` 的输出
    ///
    /// 格式见 git-status(1) 的 “Porcelain Format Version 2” 一节。
    public init(porcelainV2 output: Data) throws {
        let parsed: FfiWorkingCopyStatus

        do {
            parsed = try SpookyCoreBindings.parseWorkingCopyStatus(output: output)
        } catch FfiStatusParseError.InvalidRecord(let record) {
            throw StatusParseError(record: record)
        }

        self.init(
            branch: BranchStatus(ffi: parsed.branch),
            entries: parsed.entries.map(StatusEntry.init(ffi:))
        )
    }

    /// 请求生产者生成 NUL 分隔的状态输出，再使用同一解析器处理。
    package static func load(
        from transport: some GitTransportPort,
        collapsesUntrackedDirectories: Bool,
        options: ExecutionOptions
    ) async throws -> Self {
        let result = try await transport.execute(
            [
                "status",
                "--porcelain=v2",
                "-z",
                "--branch",
                collapsesUntrackedDirectories ? "--untracked-files=normal" : "--untracked-files=all",
            ],
            input: nil,
            options: options,
            onOutput: nil
        )

        return try WorkingCopyStatus(porcelainV2: result.standardOutput)
    }

    /// 先验证整份输出，再供状态展示或精确文件快照过滤使用。
    package static func records(in output: Data) throws -> (branch: BranchStatus, records: [Record]) {
        let parsed: FfiWorkingCopyStatusRecords

        do {
            parsed = try SpookyCoreBindings.parseWorkingCopyStatusRecords(output: output)
        } catch FfiStatusParseError.InvalidRecord(let record) {
            throw StatusParseError(record: record)
        }

        // 按 Rust 返回的字节偏移从原始输出直接切片，确保 Data 从 0 开始且避免经 FFI 重复拷贝原始字节。
        let records: [Record] = try output.withUnsafeBytes { buffer in
            try parsed.records.map { item in
                let start = Int(item.rawStart)
                let count = Int(item.rawLen)

                guard let base = buffer.baseAddress, start >= 0, count >= 0, start <= buffer.count - count else {
                    throw StatusParseError(record: item.entry?.path ?? "")
                }

                let raw = count > 0 ? Data(bytes: base + start, count: count) : Data()

                return Record(raw: raw, entry: item.entry.map(StatusEntry.init(ffi:)))
            }
        }

        return (BranchStatus(ffi: parsed.branch), records)
    }
}

// MARK: - Private

extension BranchStatus {
    /// 从 FFI 分支状态构造领域模型。
    fileprivate init(ffi branch: FfiBranchStatus) {
        self.init(
            head: branch.head,
            oid: branch.oid,
            upstream: branch.upstream,
            ahead: Int(branch.ahead),
            behind: Int(branch.behind)
        )
    }
}

extension FileChange {
    /// 从 FFI 文件变化枚举构造领域模型。
    fileprivate init(ffi change: FfiFileChange) {
        switch change {
        case .modified:
            self = .modified

        case .typeChanged:
            self = .typeChanged

        case .added:
            self = .added

        case .deleted:
            self = .deleted

        case .renamed:
            self = .renamed

        case .copied:
            self = .copied

        case .unmerged:
            self = .unmerged
        }
    }
}

extension StatusEntry.Kind {
    /// 从 FFI 状态条目类别枚举构造领域模型。
    fileprivate init(ffi kind: FfiStatusEntryKind) {
        switch kind {
        case .tracked:
            self = .tracked

        case .conflicted:
            self = .conflicted

        case .untracked:
            self = .untracked

        case .ignored:
            self = .ignored

        case .unchanged:
            self = .unchanged
        }
    }
}

extension StatusEntry {
    /// 从 FFI 状态条目构造领域模型。
    fileprivate init(ffi entry: FfiStatusEntry) {
        self.init(
            kind: Kind(ffi: entry.kind),
            path: entry.path,
            originalPath: entry.originalPath,
            staged: entry.staged.map(FileChange.init(ffi:)),
            unstaged: entry.unstaged.map(FileChange.init(ffi:)),
            conflict: entry.conflict.map(ConflictStages.init(ffi:))
        )
    }
}
