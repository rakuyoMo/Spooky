import SpookyCoreBindings

// MARK: - NavigationHistory

/// 一个窗口的后退 / 前进记录：按到达顺序排列的视图引用，以及当前所在的位置。
public struct NavigationHistory: Sendable, Equatable {
    /// 到达过的视图，最早的在前。
    public private(set) var entries: [ViewReference] = []

    /// 当前视图在 `entries` 中的位置；还没有记录时为 −1。
    public private(set) var index = -1

    /// 当前所在的视图。
    public var current: ViewReference? {
        entries.indices.contains(index) ? entries[index] : nil
    }

    /// 当前位置之前还有视图。
    public var canGoBack: Bool { index > 0 }

    /// 当前位置之后还有视图。
    public var canGoForward: Bool { index < entries.count - 1 }

    /// 后退会到达的视图，不移动位置；已在最前面时为 nil。
    public var previous: ViewReference? {
        canGoBack ? entries[index - 1] : nil
    }

    /// 前进会到达的视图，不移动位置；已在最后面时为 nil。
    public var next: ViewReference? {
        canGoForward ? entries[index + 1] : nil
    }

    /// 创建空的导航记录。
    public init() { }

    /// 记下新到达的视图：与当前视图规范等价时不记；从中间位置到达新视图时，截断当前位置之后的记录。
    public mutating func record(_ reference: ViewReference) {
        let delta = navigationCursorRecord(
            len: UInt64(entries.count),
            index: Int64(index),
            matchesCurrent: reference == current
        )

        guard delta.changed else {
            return
        }

        entries.removeSubrange(Int(delta.truncatedTo)...)
        entries.append(reference)
        index = Int(delta.index)
    }

    /// 退到上一个视图并返回它；已在最前面时返回 nil。
    public mutating func goBack() -> ViewReference? {
        guard
            let nextIndex = navigationCursorGoBack(
                len: UInt64(entries.count),
                index: Int64(index)
            )
        else {
            return nil
        }

        index = Int(nextIndex)
        return entries[index]
    }

    /// 进到下一个视图并返回它；已在最后面时返回 nil。
    public mutating func goForward() -> ViewReference? {
        guard
            let nextIndex = navigationCursorGoForward(
                len: UInt64(entries.count),
                index: Int64(index)
            )
        else {
            return nil
        }

        index = Int(nextIndex)
        return entries[index]
    }
}
