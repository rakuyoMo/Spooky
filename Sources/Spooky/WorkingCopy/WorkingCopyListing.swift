import AppKit
import SpookyDomain
import SpookyKit

// MARK: - WorkingCopyListMode

/// 工作区文件列表的显示模式，所有仓库共用一个选择并跨重启保留。
enum WorkingCopyListMode: Int {
    /// 平铺：每行一个文件，显示仓库内的相对路径。
    case list = 0

    /// 树形：按目录组织文件，只显示末级名称。
    case tree = 1

    /// 全部文件：树形里同时显示没有改动的已跟踪文件。
    case allFiles = 2

    /// 全局显示模式的偏好键，值是模式的原始值；没有单独记过的仓库以它为初始值。
    private static let storageKey = "workingCopyViewMode"

    /// 按仓库记的显示模式的偏好键；值以仓库的显示路径为键，记模式的原始值。
    static let repositoryStorageKey = "workingCopyViewModes"

    /// 是否按目录组织。
    var isTree: Bool { self != .list }

    /// 仓库的显示模式；这个仓库没有记过时取全局的显示模式，都没有或记录无法识别时为平铺。
    ///
    /// - Parameters:
    ///   - repository: 显示的仓库。
    ///   - persistence: 保存偏好的持久化端口。
    static func stored(for repository: RepositoryLocation, persistence: any PersistencePort) -> Self {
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
    static func store(_ mode: Self, for repository: RepositoryLocation, persistence: any PersistencePort) {
        var modes = persistence.integerDictionary(forKey: repositoryStorageKey) ?? [:]
        modes[repository.displayPath] = mode.rawValue
        persistence.set(modes, forKey: repositoryStorageKey)
    }

    /// 经 `UserDefaults` 读取仓库的显示模式，供视图与隔离偏好域测试使用。
    static func stored(for repository: RepositoryLocation, defaults: UserDefaults = .standard) -> Self {
        stored(for: repository, persistence: UserDefaultsPersistence(defaults: defaults))
    }

    /// 经 `UserDefaults` 记住仓库的显示模式，供视图与隔离偏好域测试使用。
    static func store(_ mode: Self, for repository: RepositoryLocation, defaults: UserDefaults = .standard) {
        store(mode, for: repository, persistence: UserDefaultsPersistence(defaults: defaults))
    }
}

// MARK: - WorkingCopyPreferences

/// 工作区列表的全局偏好：显示被忽略与 assume-unchanged 文件、双击与空格的动作、字号、截断方式与表头排序。
enum WorkingCopyPreferences {
    /// 双击文件的动作。
    enum DoubleClickAction: String, CaseIterable {
        /// 用默认程序打开。
        case openFile

        /// 用比较工具对比 HEAD 版本与工作区文件。
        case openDiff
    }

    /// 文件列表里空格键的动作。
    enum SpacebarAction: String, CaseIterable {
        /// 切换所选文件的暂存状态。
        case toggleStaging

        /// 打开 Quick Look 预览。
        case quickLook
    }

    /// 文件列表的字号档位。
    enum FontSize: String, CaseIterable {
        /// 系统正文字号。
        case regular

        /// 12 pt。
        case medium

        /// 对应的字号。
        var pointSize: CGFloat {
            self == .regular ? NSFont.systemFontSize : 12
        }
    }

    /// 长文件名的截断位置。
    enum Truncation: String, CaseIterable {
        /// 截掉开头，保留文件名。
        case beginning

        /// 截掉中间，保留首尾。
        case middle

        /// 对应的换行模式。
        var lineBreakMode: NSLineBreakMode {
            self == .beginning ? .byTruncatingHead : .byTruncatingMiddle
        }
    }

    /// 是否显示被忽略的文件。
    static let showIgnored = "workingCopyShowIgnored"

    /// 进行中的操作有冲突时是否只显示冲突文件；默认关，操作结束后保留。
    static let showOnlyConflicts = "workingCopyShowOnlyConflicts"

    /// 进行中的操作没有任何改动时，提交或继续前是否确认空提交；默认开，关掉后直接保留空提交。
    static let warnsEmptyCommit = "workingCopyWarnsEmptyCommit"

    /// 是否显示 assume-unchanged 文件。
    static let showAssumeUnchanged = "workingCopyShowAssumeUnchanged"

    /// 双击文件的动作，取值见 ``DoubleClickAction``。
    static let doubleClickAction = "workingCopyDoubleClickAction"

    /// 双击子模块时在 Spooky 里把它当仓库打开，而不是执行双击文件的动作；默认开。
    static let doubleClickOpensSubmodules = "workingCopyDoubleClickOpensSubmodules"

    /// 空格键的动作，取值见 ``SpacebarAction``。
    static let spacebarAction = "workingCopySpacebarAction"

    /// 文件列表字号，取值见 ``FontSize``。
    static let fontSize = "workingCopyFontSize"

    /// 长文件名的截断位置，取值见 ``Truncation``。
    static let truncation = "workingCopyTruncation"

    /// 丢弃块或行之前是否先确认；没有记录时确认。
    static let warnsDiscardingChunks = "workingCopyWarnDiscardingChunks"

    /// 文件列表的表头排序，按优先级逐级保存列名与方向。
    static let sortOrder = "workingCopySortOrder"

    /// 没有保存过排序时的表头排序：先按路径升序，再按状态；状态与第一次点表头时一样降序，已暂存的在前。
    static var defaultSortDescriptors: [NSSortDescriptor] {
        [
            NSSortDescriptor(key: "path", ascending: true),
            NSSortDescriptor(key: "status", ascending: false),
        ]
    }

    /// 可以排序的列，与文件列表的列标识相同。
    private static let sortKeys: Set = ["path", "status"]

    /// 所有仓库与窗口共用的表头排序；没有记录，或记录里有不认识的列、重复的列与缺少方向时，用默认排序。
    ///
    /// - Parameter defaults: 保存偏好的位置，测试使用独立的偏好域。
    static func sortDescriptors(defaults: UserDefaults = .standard) -> [NSSortDescriptor] {
        guard
            let records = defaults.array(forKey: sortOrder) as? [[String: Any]],
            !records.isEmpty
        else { return defaultSortDescriptors }

        var descriptors: [NSSortDescriptor] = []

        for record in records {
            guard
                let key = record["key"] as? String,
                let ascending = record["ascending"] as? Bool,
                sortKeys.contains(key),
                !descriptors.contains(where: { $0.key == key })
            else { return defaultSortDescriptors }

            descriptors.append(NSSortDescriptor(key: key, ascending: ascending))
        }

        return descriptors
    }

    /// 记住表头排序，之后打开的仓库与窗口都沿用它；不认识的列不保存。
    ///
    /// - Parameters:
    ///   - descriptors: 表格当前的排序。
    ///   - defaults: 保存偏好的位置，测试使用独立的偏好域。
    static func storeSortDescriptors(_ descriptors: [NSSortDescriptor], defaults: UserDefaults = .standard) {
        let records: [[String: Any]] = descriptors.compactMap { descriptor in
            guard let key = descriptor.key, sortKeys.contains(key) else { return nil }

            return ["key": key, "ascending": descriptor.ascending]
        }

        defaults.set(records, forKey: sortOrder)
    }
}

// MARK: - WorkingTreeFileListing

/// 工作区列表在 Git 状态之外补充的文件清单；只在打开对应的显示选项时读取，未读取的部分为 nil。
struct WorkingTreeFileListing: Equatable {
    /// 暂存区里的全部文件；显示全部文件或 assume-unchanged 文件时读取。
    let index: [IndexFile]?

    /// 被忽略的文件与目录；显示被忽略文件时读取。
    let ignored: [String]?

    /// 暂存区里的路径，供逐行查询。
    let indexPaths: Set<String>

    /// 标记了 assume-unchanged 的路径，供逐行查询。
    let assumeUnchanged: Set<String>

    /// 被忽略的路径，供逐行查询。
    let ignoredPaths: Set<String>

    /// 由读取到的清单创建；没有读取的部分传 nil。
    init(index: [IndexFile]? = nil, ignored: [String]? = nil) {
        self.index = index
        self.ignored = ignored
        indexPaths = Set((index ?? []).map(\.path))
        assumeUnchanged = Set((index ?? []).filter(\.assumeUnchanged).map(\.path))
        ignoredPaths = Set(ignored ?? [])
    }
}

// MARK: - WorkingCopyListing

/// 由 Git 状态、补充清单与显示选项算出列表里的条目；只决定显示，不改变 Git 状态模型。
struct WorkingCopyListing: Equatable {
    /// 当前显示模式。
    var mode = WorkingCopyListMode.list

    /// 是否显示被忽略的文件。
    var showsIgnored = false

    /// 是否显示 assume-unchanged 文件。
    var showsAssumeUnchanged = false

    /// 只看冲突时保留的文件路径；为 nil 时不按冲突过滤。
    var conflictPaths: Set<String>? = nil

    /// 进行中的操作里已经解决的冲突文件；解决成与 HEAD 相同、已不在状态里的也照样列出。
    var resolvedPaths: Set<String> = []

    /// 工具栏搜索框的内容，按路径或文件名过滤。
    var filter = ""

    /// 列表按目录组织：树形与全部文件模式在没有搜索内容时；有搜索内容时按平铺写出完整路径。
    var showsTree: Bool {
        mode.isTree && filter.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    /// 路径包含搜索内容时匹配；不区分大小写，组合与分解两种 Unicode 写法视为相同。
    static func matches(_ entry: StatusEntry, query: String) -> Bool {
        [entry.path, entry.originalPath]
            .compactMap { $0 }
            .contains { $0.range(of: query, options: .caseInsensitive) != nil }
    }

    /// 两次显示的选项相同：显示模式、被忽略与 assume-unchanged 开关、是否只看冲突与搜索内容都没有变，列表的变化只来自数据。
    func hasSameOptions(as other: Self) -> Bool {
        mode == other.mode
            && showsIgnored == other.showsIgnored
            && showsAssumeUnchanged == other.showsAssumeUnchanged
            && (conflictPaths == nil) == (other.conflictPaths == nil)
            && filter == other.filter
    }

    /// 列表条目：状态里的改动在前，按选项补出的被忽略、未改动与 assume-unchanged 文件在后，再按搜索过滤。
    ///
    /// 解决后与 HEAD 相同、已不在状态里的冲突文件补成未改动的条目；只看冲突时只列冲突文件，不补其它文件。
    func entries(status: [StatusEntry], files: WorkingTreeFileListing) -> [StatusEntry] {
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
