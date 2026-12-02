import AppKit
import SpookyDomain
import SpookyMacAdapters

// MARK: - WorkingCopyListMode + UserDefaults

extension WorkingCopyListMode {
    /// 经 `UserDefaults` 读取仓库的显示模式，供视图与隔离偏好域测试使用。
    static func stored(for repository: RepositoryLocation, defaults: UserDefaults = .standard) -> Self {
        stored(for: repository, persistence: UserDefaultsPersistence(defaults: defaults))
    }

    /// 经 `UserDefaults` 记住仓库的显示模式，供视图与隔离偏好域测试使用。
    static func store(_ mode: Self, for repository: RepositoryLocation, defaults: UserDefaults = .standard) {
        store(mode, for: repository, persistence: UserDefaultsPersistence(defaults: defaults))
    }
}

// MARK: - WorkingCopyPreferences + AppKit

extension WorkingCopyPreferences.FontSize {
    /// 对应的字号。
    var pointSize: CGFloat {
        self == .regular ? NSFont.systemFontSize : 12
    }
}

extension WorkingCopyPreferences.Truncation {
    /// 对应的换行模式。
    var lineBreakMode: NSLineBreakMode {
        self == .beginning ? .byTruncatingHead : .byTruncatingMiddle
    }
}

extension WorkingCopyPreferences {
    /// 可以排序的列，与文件列表的列标识相同。
    private static let sortKeys: Set = ["path", "status"]

    /// 没有保存过排序时的表头排序：先按路径升序，再按状态；状态与第一次点表头时一样降序，已暂存的在前。
    static var defaultSortDescriptors: [NSSortDescriptor] {
        [
            NSSortDescriptor(key: "path", ascending: true),
            NSSortDescriptor(key: "status", ascending: false),
        ]
    }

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
