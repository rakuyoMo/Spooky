import Foundation

// MARK: - ConflictStages

/// 冲突文件在索引中的三方版本，取自 porcelain v2 的 `u` 记录；stage 1 / 2 / 3 依次是共同祖先、我方与对方。
public struct ConflictStages: Sendable, Equatable {
    /// 共同祖先版本的对象哈希；两侧各自新增同名文件时没有共同祖先。
    public let base: String?

    /// 我方版本的对象哈希；我方删除了文件时为 nil。
    public let ours: String?

    /// 对方版本的对象哈希；对方删除了文件时为 nil。
    public let theirs: String?

    /// 工作区里是否还有这个文件。
    public let existsInWorktree: Bool

    /// 共同祖先版本的文件模式，如 `100644`；没有共同祖先时为 nil。
    public let baseMode: String?

    /// 我方版本的文件模式；我方删除了文件时为 nil。
    public let oursMode: String?

    /// 对方版本的文件模式；对方删除了文件时为 nil。
    public let theirsMode: String?

    /// 以索引中三方版本的哈希、模式与工作区存在标记建立冲突阶段信息。
    package init(
        base: String?,
        ours: String?,
        theirs: String?,
        existsInWorktree: Bool,
        baseMode: String?,
        oursMode: String?,
        theirsMode: String?
    ) {
        self.base = base
        self.ours = ours
        self.theirs = theirs
        self.existsInWorktree = existsInWorktree
        self.baseMode = baseMode
        self.oursMode = oursMode
        self.theirsMode = theirsMode
    }
}

extension ConflictStages {
    /// 解析 `u <XY> <sub> <m1> <m2> <m3> <mW> <h1> <h2> <h3> <path>` 的模式与哈希；模式为 000000 的一侧不存在。
    ///
    /// - Parameters:
    ///   - fields: 已按空格切好的 11 个字段。
    ///   - record: 原始记录，格式错误时随错误返回。
    init(unmerged fields: [String], record: String) throws {
        let modes = Array(fields[3 ... 6])
        let hashes = Array(fields[7 ... 9])

        // 模式是 6 位八进制数；哈希长度随仓库的对象格式变化，只校验是十六进制
        guard
            modes.allSatisfy({ $0.count == 6 && $0.allSatisfy { ("0" ... "7").contains($0) } }),
            hashes.allSatisfy(GitObjectID.isValid)
        else {
            throw StatusParseError(record: record)
        }

        /// 模式为 000000 的 stage 不在索引中。
        func stage(_ index: Int) -> String? {
            modes[index] == "000000" ? nil : hashes[index]
        }

        /// 在索引中的 stage 的文件模式。
        func mode(_ index: Int) -> String? {
            modes[index] == "000000" ? nil : modes[index]
        }

        self.init(
            base: stage(0),
            ours: stage(1),
            theirs: stage(2),
            existsInWorktree: modes[3] != "000000",
            baseMode: mode(0),
            oursMode: mode(1),
            theirsMode: mode(2)
        )
    }
}

extension ConflictStages {
    /// 我方与对方都是普通文件；删除了文件、符号链接或子模块的一侧不能逐行合并。
    public var hasRegularFilesOnBothSides: Bool {
        [oursMode, theirsMode].allSatisfy { $0?.hasPrefix("100") ?? false }
    }

    /// 一侧相对共同祖先的改动：这一侧没有版本是删除，没有共同祖先是新增，其余是修改。
    ///
    /// - Parameter theirs: 取对方一侧；为 false 时取我方。
    public func change(theirs: Bool) -> ConflictChange {
        guard (theirs ? self.theirs : ours) != nil else {
            return .deleted
        }

        return base == nil ? .added : .modified
    }
}

// MARK: - ConflictChange

/// 冲突一侧的版本相对共同祖先的改动。
public enum ConflictChange: Sendable, Equatable {
    /// 共同祖先里没有这个文件。
    case added

    /// 两边都有，内容或模式变了。
    case modified

    /// 这一侧删除了文件。
    case deleted
}

// MARK: - ConflictKind

/// 冲突的类型，对应 porcelain 记录里未合并文件的七种 XY。
public enum ConflictKind: String, Sendable, CaseIterable {
    /// `UU`：两侧都修改了文件。
    case bothModified

    /// `AA`：两侧各自新增了同名文件。
    case bothAdded

    /// `DD`：两侧都删除了文件。
    case bothDeleted

    /// `AU`：只有我方新增了文件。
    case addedByUs

    /// `UA`：只有对方新增了文件。
    case addedByThem

    /// `DU`：我方删除了文件，对方修改了它。
    case deletedByUs

    /// `UD`：对方删除了文件，我方修改了它。
    case deletedByThem
}

extension StatusEntry {
    /// 冲突文件的冲突类型；XY 的 X 是我方的变化，Y 是对方的变化。非冲突文件为 nil。
    public var conflictKind: ConflictKind? {
        guard kind == .conflicted else {
            return nil
        }

        switch (staged, unstaged) {
        case (.added, .added): return .bothAdded
        case (.deleted, .deleted): return .bothDeleted
        case (.added, .unmerged): return .addedByUs
        case (.unmerged, .added): return .addedByThem
        case (.deleted, .unmerged): return .deletedByUs
        case (.unmerged, .deleted): return .deletedByThem
        default: return .bothModified
        }
    }
}

// MARK: - ConflictContents

/// 冲突向导显示的三方原文与工作区里的当前文件；缺少的一侧为 nil。
public struct ConflictContents: Sendable, Equatable {
    /// 共同祖先版本。
    public let base: Data?

    /// 我方版本。
    public let ours: Data?

    /// 对方版本。
    public let theirs: Data?

    /// 工作区里的当前文件，通常带着 Git 写入的冲突标记；文件已不在工作区时为 nil。
    public let worktree: Data?

    /// 工作区文件在它所在机器上的修改时间；文件不在工作区或读不到时为 nil。
    public var worktreeModified: Date? = nil

    /// 汇合索引三方内容与当前工作区文件，保留工作区版本的时间。
    package init(base: Data?, ours: Data?, theirs: Data?, worktree: Data?, worktreeModified: Date? = nil) {
        self.base = base
        self.ours = ours
        self.theirs = theirs
        self.worktree = worktree
        self.worktreeModified = worktreeModified
    }
}

extension ConflictContents {
    /// 冲突块的开始标记。
    private static let openingMarker = Array("<<<<<<<".utf8)

    /// 冲突块的结束标记。
    private static let closingMarker = Array(">>>>>>>".utf8)

    /// 工作区文件已是手动编辑或合并工具得到的结果：文件还在、与两侧版本都不同，且不再含有冲突标记。
    public var isManuallyEdited: Bool {
        guard let worktree, worktree != ours, worktree != theirs else {
            return false
        }

        let lines = worktree.split(separator: 10, omittingEmptySubsequences: false)

        // 冲突块以 <<<<<<< 行开始、以 >>>>>>> 行结束；两者先后都在，文件里就还有未处理的冲突
        guard let opening = lines.firstIndex(where: { $0.starts(with: Self.openingMarker) }) else {
            return true
        }

        return !lines[opening...].contains { $0.starts(with: Self.closingMarker) }
    }
}

// MARK: - ConflictVersion

/// 冲突文件可以恢复到的版本；恢复只改工作区，文件仍是未解决的冲突。
public enum ConflictVersion: Sendable {
    /// 由三方版本重新生成带冲突标记的合并结果，撤回已做的编辑或解决。
    case unmerged

    /// 我方版本。
    case ours

    /// 对方版本。
    case theirs

    /// 共同祖先版本。
    case base
}

// MARK: - ConflictResolutionError

/// 冲突向导的写入不满足前提，界面负责本地化。
public enum ConflictResolutionError: Error, Sendable, Equatable {
    /// 所选文件都没有要恢复或采用的那个版本。
    case versionUnavailable
}
