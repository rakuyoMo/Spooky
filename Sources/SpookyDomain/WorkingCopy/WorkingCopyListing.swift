import Foundation

// MARK: - WorkingCopyListMode

/// 工作区文件列表的显示模式，所有仓库共用一个选择并跨重启保留。
public enum WorkingCopyListMode: Int, Sendable, Equatable, Hashable {
    /// 平铺：每行一个文件，显示仓库内的相对路径。
    case list = 0

    /// 树形：按目录组织文件，只显示末级名称。
    case tree = 1

    /// 全部文件：树形里同时显示没有改动的已跟踪文件。
    case allFiles = 2

    /// 全局显示模式的偏好键，值是模式的原始值；没有单独记过的仓库以它为初始值。
    private static let storageKey = "workingCopyViewMode"

    /// 按仓库记的显示模式的偏好键；值以仓库的显示路径为键，记模式的原始值。
    public static let repositoryStorageKey = "workingCopyViewModes"

    /// 是否按目录组织。
    public var isTree: Bool { self != .list }

    /// 仓库的显示模式；这个仓库没有记过时取全局的显示模式，都没有或记录无法识别时为平铺。
    ///
    /// - Parameters:
    ///   - repository: 显示的仓库。
    ///   - persistence: 保存偏好的持久化端口。
    public static func stored(for repository: RepositoryLocation, persistence: any PersistencePort) -> Self {
        let modes = persistence.integerDictionary(forKey: repositoryStorageKey)
        let rawValue = modes?[repository.displayPath] ?? (persistence.integer(forKey: storageKey) ?? 0)

        return Self(rawValue: rawValue) ?? .list
    }

    /// 记住这个仓库的显示模式，其它仓库不受影响。
    ///
    /// - Parameters:
    ///   - mode: 显示模式。
    ///   - repository: 显示的仓库。
    ///   - persistence: 保存偏好的持久化端口。
    public static func store(_ mode: Self, for repository: RepositoryLocation, persistence: any PersistencePort) {
        var modes = persistence.integerDictionary(forKey: repositoryStorageKey) ?? [:]
        modes[repository.displayPath] = mode.rawValue
        persistence.set(modes, forKey: repositoryStorageKey)
    }
}

// MARK: - WorkingCopyPreferences

/// 工作区列表的全局偏好键与纯枚举选项：显示被忽略与 assume-unchanged 文件、双击与空格的动作、字号、截断方式与表头排序。
public enum WorkingCopyPreferences {
    /// 双击文件的动作。
    public enum DoubleClickAction: String, CaseIterable, Sendable {
        /// 用默认程序打开。
        case openFile

        /// 用比较工具对比 HEAD 版本与工作区文件。
        case openDiff
    }

    /// 文件列表里空格键的动作。
    public enum SpacebarAction: String, CaseIterable, Sendable {
        /// 切换所选文件的暂存状态。
        case toggleStaging

        /// 打开 Quick Look 预览。
        case quickLook
    }

    /// 文件列表的字号档位。
    public enum FontSize: String, CaseIterable, Sendable {
        /// 系统正文字号。
        case regular

        /// 12 pt。
        case medium
    }

    /// 长文件名的截断位置。
    public enum Truncation: String, CaseIterable, Sendable {
        /// 截掉开头，保留文件名。
        case beginning

        /// 截掉中间，保留首尾。
        case middle
    }

    /// 是否显示被忽略的文件。
    public static let showIgnored = "workingCopyShowIgnored"

    /// 进行中的操作有冲突时是否只显示冲突文件；默认关，操作结束后保留。
    public static let showOnlyConflicts = "workingCopyShowOnlyConflicts"

    /// 进行中的操作没有任何改动时，提交或继续前是否确认空提交；默认开，关掉后直接保留空提交。
    public static let warnsEmptyCommit = "workingCopyWarnsEmptyCommit"

    /// 是否显示 assume-unchanged 文件。
    public static let showAssumeUnchanged = "workingCopyShowAssumeUnchanged"

    /// 双击文件的动作，取值见 ``DoubleClickAction``。
    public static let doubleClickAction = "workingCopyDoubleClickAction"

    /// 双击子模块时在 Spooky 里把它当仓库打开，而不是执行双击文件的动作；默认开。
    public static let doubleClickOpensSubmodules = "workingCopyDoubleClickOpensSubmodules"

    /// 空格键的动作，取值见 ``SpacebarAction``。
    public static let spacebarAction = "workingCopySpacebarAction"

    /// 文件列表字号，取值见 ``FontSize``。
    public static let fontSize = "workingCopyFontSize"

    /// 长文件名的截断位置，取值见 ``Truncation``。
    public static let truncation = "workingCopyTruncation"

    /// 丢弃块或行之前是否先确认；没有记录时确认。
    public static let warnsDiscardingChunks = "workingCopyWarnDiscardingChunks"

    /// 文件列表的表头排序，按优先级逐级保存列名与方向。
    public static let sortOrder = "workingCopySortOrder"
}

// MARK: - WorkingTreeFileListing

/// 工作区列表在 Git 状态之外补充的文件清单；只在打开对应的显示选项时读取，未读取的部分为 nil。
public struct WorkingTreeFileListing: Equatable, Sendable {
    /// 暂存区里的全部文件；显示全部文件或 assume-unchanged 文件时读取。
    public let index: [IndexFile]?

    /// 被忽略的文件与目录；显示被忽略文件时读取。
    public let ignored: [String]?

    /// 暂存区里的路径，供逐行查询。
    public let indexPaths: Set<String>

    /// 标记了 assume-unchanged 的路径，供逐行查询。
    public let assumeUnchanged: Set<String>

    /// 被忽略的路径，供逐行查询。
    public let ignoredPaths: Set<String>

    /// 由读取到的清单创建；没有读取的部分传 nil。
    public init(index: [IndexFile]? = nil, ignored: [String]? = nil) {
        self.index = index
        self.ignored = ignored
        indexPaths = Set((index ?? []).map(\.path))
        assumeUnchanged = Set((index ?? []).filter(\.assumeUnchanged).map(\.path))
        ignoredPaths = Set(ignored ?? [])
    }
}

// MARK: - WorkingCopyListing

/// 由 Git 状态、补充清单与显示选项算出列表里的条目；只决定显示，不改变 Git 状态模型。
public struct WorkingCopyListing: Equatable, Sendable {
    /// 当前显示模式。
    public var mode = WorkingCopyListMode.list

    /// 是否显示被忽略的文件。
    public var showsIgnored = false

    /// 是否显示 assume-unchanged 文件。
    public var showsAssumeUnchanged = false

    /// 只看冲突时保留的文件路径；为 nil 时不按冲突过滤。
    public var conflictPaths: Set<String>? = nil

    /// 进行中的操作里已经解决的冲突文件；解决成与 HEAD 相同、已不在状态里的也照样列出。
    public var resolvedPaths: Set<String> = []

    /// 工具栏搜索框的内容，按路径或文件名过滤。
    public var filter = ""

    /// 列表按目录组织：树形与全部文件模式在没有搜索内容时；有搜索内容时按平铺写出完整路径。
    public var showsTree: Bool {
        mode.isTree && filter.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    /// 创建工作区列表筛选规则。
    public init(
        mode: WorkingCopyListMode = .list,
        showsIgnored: Bool = false,
        showsAssumeUnchanged: Bool = false,
        conflictPaths: Set<String>? = nil,
        resolvedPaths: Set<String> = [],
        filter: String = ""
    ) {
        self.mode = mode
        self.showsIgnored = showsIgnored
        self.showsAssumeUnchanged = showsAssumeUnchanged
        self.conflictPaths = conflictPaths
        self.resolvedPaths = resolvedPaths
        self.filter = filter
    }

    /// 路径包含搜索内容时匹配；不区分大小写，组合与分解两种 Unicode 写法视为相同。
    public static func matches(_ entry: StatusEntry, query: String) -> Bool {
        [entry.path, entry.originalPath]
            .compactMap { $0 }
            .contains { $0.range(of: query, options: .caseInsensitive) != nil }
    }

    /// 两次显示的选项相同：显示模式、被忽略与 assume-unchanged 开关、是否只看冲突与搜索内容都没有变，列表的变化只来自数据。
    public func hasSameOptions(as other: Self) -> Bool {
        mode == other.mode
            && showsIgnored == other.showsIgnored
            && showsAssumeUnchanged == other.showsAssumeUnchanged
            && (conflictPaths == nil) == (other.conflictPaths == nil)
            && filter == other.filter
    }

    /// 列表条目：状态里的改动在前，按选项补出的被忽略、未改动与 assume-unchanged 文件在后，再按搜索过滤。
    ///
    /// 解决后与 HEAD 相同、已不在状态里的冲突文件补成未改动的条目；只看冲突时只列冲突文件，不补其它文件。
    public func entries(status: [StatusEntry], files: WorkingTreeFileListing) -> [StatusEntry] {
        var entries: [StatusEntry]

        if let conflictPaths {
            entries = status.filter { conflictPaths.contains($0.path) }

            let listed = Set(entries.map(\.path))

            entries += conflictPaths
                .subtracting(listed)
                .sorted()
                .map { StatusEntry(kind: .unchanged, path: $0) }
        } else {
            let listed = Set(status.map(\.path))

            entries = status
            entries += resolvedPaths
                .subtracting(listed)
                .sorted()
                .map { StatusEntry(kind: .unchanged, path: $0) }

            entries += supplementaryEntries(status: entries, files: files)
        }

        let query = filter.trimmingCharacters(in: .whitespacesAndNewlines)

        guard !query.isEmpty else {
            return entries
        }

        return entries.filter { Self.matches($0, query: query) }
    }

    /// 按显示选项补出的条目，状态里已有的路径不再重复列出。
    private func supplementaryEntries(status: [StatusEntry], files: WorkingTreeFileListing) -> [StatusEntry] {
        let listed = Set(status.map(\.path))
        var entries: [StatusEntry] = []

        if showsIgnored {
            entries += (files.ignored ?? [])
                .filter { !listed.contains($0) }
                .map { StatusEntry(kind: .ignored, path: $0) }
        }

        // 全部文件模式补出整个暂存区；否则只在要求时补出 assume-unchanged 文件
        let index = (files.index ?? []).filter { file in
            !listed.contains(file.path) && (mode == .allFiles || (showsAssumeUnchanged && file.assumeUnchanged))
        }

        entries += index.map { StatusEntry(kind: .unchanged, path: $0.path) }
        return entries
    }
}
