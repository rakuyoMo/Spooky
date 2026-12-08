import Foundation
import SpookyDomain

// MARK: - DiffSelectionEvent

/// 补丁行选区引擎的增量事件。
public enum DiffSelectionEvent: Sendable, Equatable {
    /// 选区作用域或修订版本发生变化（切文件 / 切侧 / 重置）。
    case scopeChanged(scope: DiffSelectionScope?, revision: UUID)

    /// 单个块的已发布选中行数发生变化。
    case hunkSelectionPublished(address: DiffHunkAddress?, selectedLineIDs: Set<Int>)
}

// MARK: - DiffLineSelectionCore

/// 单个补丁块的无头逻辑行选区模型：显示行用于范围定位，正文与无换行提示共享同一逻辑标识，不依赖 `Observation`。
@MainActor
public final class DiffLineSelectionCore {
    /// 当前用于立即绘制的选中逻辑行标识集合。
    public private(set) var selected: Set<Int> = []

    /// 松开鼠标或完成键盘 / 辅助功能动作后发布的块头计数。
    public private(set) var publishedCount = 0

    /// 范围起点（显示行序号，非补丁行标识）。
    public private(set) var anchor: Int? = nil

    /// 每个显示行对应的可选逻辑标识，上下文行为 nil。
    public private(set) var rows: [Int?] = []

    /// 范围切换后旧视图事件不能重新激活已退役模型。
    public private(set) var isActive = true

    /// 状态变化回调，供薄 `@Observable` 桥接层同步。
    public var onChange: (@MainActor () -> Void)? = nil

    /// 发布计数变化回调，供外层发出增量事件。
    public var onPublish: (@MainActor (Set<Int>) -> Void)? = nil

    /// 鼠标最初按下的位置，拖动期间不改写。
    private var dragStart: Int? = nil

    /// 本次拖动已锁定的增选或取消方向。
    private var dragSelecting: Bool? = nil

    /// 两栏视图里本次拖动按下的一栏；单栏为 nil。
    private var dragSide: DiffHunkSegment.Side? = nil

    /// 两栏视图里每个显示行只在哪一栏：删除行与它的无换行提示在左栏，新增行与它的提示在右栏；
    /// 上下文行两栏都有，为 nil。
    private var sides: [DiffHunkSegment.Side?] = []

    /// 初始没有块内容，挂载时绑定显示映射。
    public init() { }

    /// 绑定当前块的显示映射，组合块没有可选行。
    public func bind(_ hunk: DiffHunk) {
        guard isActive else { return }

        let display = DiffDisplayLine.rows(in: hunk)
        let prefixes = Dictionary(uniqueKeysWithValues: hunk.lines.map { ($0.id, $0.prefix) })

        // 每个显示行按所属逻辑行的前缀归栏；无换行提示自己没有前缀，跟着所属的行
        sides = display.map { row in
            [DiffHunkSegment.Side.old, .new].first { $0.prefix == prefixes[row.lineID] }
        }

        let allowed = Set(hunk.combinedRanges == nil ? hunk.lines.filter(\.isChange).map(\.id) : [])
        let next = display.map { allowed.contains($0.lineID) ? $0.lineID : nil }

        guard rows != next else { return }

        clear()
        rows = next
        onChange?()
    }

    /// 按下即修改当前选区，块头计数仍保持上次发布值。
    ///
    /// - Parameters:
    ///   - index: 按下的显示行序号。
    ///   - extending: 按住 ⇧ 时从范围起点扩选到这一行。
    ///   - side: 两栏视图里按下的一栏，扩选与随后的拖动按这一栏取范围；单栏为 nil，范围是连续的显示行。
    public func begin(at index: Int, extending: Bool, side: DiffHunkSegment.Side? = nil) {
        guard isActive, rows.indices.contains(index) else { return }

        dragStart = index
        dragSelecting = nil
        dragSide = side

        guard let id = rows[index] else { return }

        if extending {
            // 扩选只增不减，随后的拖动沿用增选，不会取消刚扩选进来的行
            dragSelecting = true
            extend(to: index, side: side)
        } else {
            dragSelecting = !selected.contains(id)
            toggle(id, at: index)
        }

        onChange?()
    }

    /// 沿初始位置到当前位置累计处理，回拖不撤销已经改变的单位。
    public func drag(to index: Int) {
        guard isActive, let start = dragStart, rows.indices.contains(index) else { return }

        let identifiers = span(from: start, to: index, side: dragSide).compactMap { rows[$0] }
        guard let first = identifiers.first else { return }

        if dragSelecting == nil { dragSelecting = !selected.contains(first) }

        let range = Set(identifiers)

        if dragSelecting ?? false {
            selected.formUnion(range)
        } else {
            selected.subtract(range)
        }

        onChange?()
    }

    /// 鼠标松开才把逻辑单位数量发布给块头。
    public func end() {
        cancelDrag()
        publishedCount = selected.count
        onChange?()
        onPublish?(selected)
    }

    /// Space 与辅助功能按下是完整的一次选择，立即发布。
    public func activate(at index: Int, extending: Bool = false) {
        guard isActive, rows.indices.contains(index), let id = rows[index] else { return }

        if extending {
            extend(to: index, side: nil)
        } else {
            toggle(id, at: index)
        }

        end()
    }

    /// 禁用时只结束临时拖动，不修改现有选择和范围起点。
    public func cancelDrag() {
        dragStart = nil
        dragSelecting = nil
        dragSide = nil
    }

    /// 清空本块选择与全部交互状态。
    public func clear() {
        selected = []
        publishedCount = 0
        anchor = nil
        cancelDrag()
        onChange?()
        onPublish?([])
    }

    /// 退出当前范围后清空并永久停止接收旧视图的事件。
    public func invalidate() {
        clear()
        isActive = false
        onChange?()
    }

    /// 单击取消时清空范围起点，添加时记住当前显示行。
    private func toggle(_ id: Int, at index: Int) {
        if selected.contains(id) {
            selected.remove(id)
            anchor = nil
        } else {
            selected.insert(id)
            anchor = index
        }
    }

    /// 无起点时取最后一个已选显示行，空选区则从块首开始；`side` 是两栏视图里点到的一栏，单栏为 nil。
    private func extend(to index: Int, side: DiffHunkSegment.Side?) {
        let start = anchor ?? rows.indices.last { rows[$0].map { selected.contains($0) } ?? false } ?? 0
        anchor = start

        selected.formUnion(span(from: start, to: index, side: side).compactMap { rows[$0] })
    }

    /// 从一个显示行到另一个显示行经过的显示行，含两端，按从起点到终点的顺序排列。
    ///
    /// 单栏，以及两栏里起点在另一栏时，经过两者之间连续的显示行，即按补丁的顺序取两点之间的全部改动行。
    /// 两栏里起点也在终点所在的一栏时，只经过两者之间这一栏的增删行。
    ///
    /// - Parameters:
    ///   - start: 起点的显示行序号。
    ///   - end: 终点的显示行序号。
    ///   - side: 两栏视图里终点所在的一栏；单栏为 nil。
    private func span(from start: Int, to end: Int, side: DiffHunkSegment.Side?) -> [Int] {
        let between = start <= end ? Array(start ... end) : Array((end ... start).reversed())

        // 单栏与跨栏取两者之间的全部显示行；上下文行两栏都有，以它为起点算在终点这一栏
        guard let side, (sides[start] ?? side) == side else { return between }

        return between.filter { sides[$0] == side }
    }
}

// MARK: - DiffSelectionStoreCore

/// 会话当前文件和暂存侧的无头行选区存储：按完整块原文字节指纹在成功重载后复用模型，
/// 跨边界只传递块地址与逻辑行集合，不依赖 `Observation`。
@MainActor
public final class DiffSelectionStoreCore {
    /// 延迟确认捕获的块身份，阻止切走再切回后误清掉新选区。
    public struct Target {
        /// 发起动作时的文件与暂存侧。
        public let scope: DiffSelectionScope

        /// 完整原始块字节指纹。
        public let raw: Data

        /// 发起动作时的无头选择模型实例。
        public let selection: DiffLineSelectionCore
    }

    /// 当前快照中一个普通块的绑定。
    private struct Entry {
        /// 仅用于当前快照寻址的文件段与块序号。
        let address: DiffHunkAddress

        /// 跨重载身份只由原始块字节决定。
        let raw: Data

        /// 可复用的逻辑选择模型。
        let selection: DiffLineSelectionCore
    }

    /// 当前作用域，切换后不恢复旧作用域的选择。
    public private(set) var scope: DiffSelectionScope? = nil

    /// 文件 / 侧 / 设置重置时更新，普通重载不重建整个视图树。
    public private(set) var revision = UUID()

    /// 状态变更回调。
    public var onEvent: (@MainActor (DiffSelectionEvent) -> Void)? = nil

    /// 当前快照的行选择映射。
    private var entries: [Entry] = []

    /// 异步事件流续体表。
    private var streamContinuations: [UUID: AsyncStream<DiffSelectionEvent>.Continuation] = [:]

    /// 创建无头行选区存储。
    public init() { }

    /// 订阅增量选区事件流。
    public func events() -> AsyncStream<DiffSelectionEvent> {
        let id = UUID()
        let (stream, continuation) = AsyncStream<DiffSelectionEvent>.makeStream()
        streamContinuations[id] = continuation
        continuation.onTermination = { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.streamContinuations.removeValue(forKey: id)
            }
        }
        return stream
    }

    /// 切换到当前文件 / 侧，退役旧视图仍可能持有的模型。
    public func setScope(_ row: StatusRowID?, side: DiffSide) {
        let next = row.map { DiffSelectionScope(row: $0, side: side) }
        guard next != scope else { return }

        scope = next
        reset()
    }

    /// 成功读取后按块原文字节指纹逐块匹配复用，重复原文仍各自保有独立模型。
    public func reconcile(_ diff: RepositoryDiff?) {
        var previous = Dictionary(grouping: entries, by: \.raw)
        var next: [Entry] = []

        for file in diff?.files ?? [] {
            for hunk in file.hunks where hunk.combinedRanges == nil {
                let address = DiffHunkAddress(fileID: file.id, hunkID: hunk.id)
                let selection: DiffLineSelectionCore

                if var matches = previous[hunk.rawContent], !matches.isEmpty {
                    selection = matches.removeFirst().selection
                    previous[hunk.rawContent] = matches
                } else {
                    selection = DiffLineSelectionCore()
                }

                selection.onPublish = { [weak self] selected in
                    self?.emit(.hunkSelectionPublished(address: address, selectedLineIDs: selected))
                }
                selection.bind(hunk)
                selection.end()
                next.append(Entry(address: address, raw: hunk.rawContent, selection: selection))
            }
        }

        for entry in previous.values.joined() { entry.selection.invalidate() }
        entries = next
    }

    /// 当前快照的普通块选区模型；组合 Diff 不进入可写选择路径。
    public func selection(file: Int, hunk: Int) -> DiffLineSelectionCore? {
        let address = DiffHunkAddress(fileID: file, hunkID: hunk)
        return entries.first { $0.address == address }?.selection
    }

    /// 捕获本次确认真正执行后应清空的原文块。
    public func target(file: Int, hunk: Int) -> Target? {
        let address = DiffHunkAddress(fileID: file, hunkID: hunk)
        guard let scope, let entry = entries.first(where: { $0.address == address }) else { return nil }

        return Target(scope: scope, raw: entry.raw, selection: entry.selection)
    }

    /// 动作被接受后只清发起块；作用域切换或原文变化后的确认不影响新状态。
    public func clear(_ target: Target?) {
        guard
            let target, target.scope == scope,
            entries.contains(where: { $0.raw == target.raw && $0.selection === target.selection })
        else { return }

        target.selection.clear()
    }

    /// 设置重置时保留当前作用域，但退役全部旧模型与视图身份。
    public func reset() {
        for entry in entries { entry.selection.invalidate() }
        entries = []
        revision = UUID()
        emit(.scopeChanged(scope: scope, revision: revision))
    }

    /// 显式关闭并释放全部模型与事件流。
    public func close() {
        scope = nil
        reset()

        for continuation in streamContinuations.values {
            continuation.finish()
        }

        streamContinuations.removeAll()
    }

    /// 向回调与流消费者广播选区增量事件。
    private func emit(_ event: DiffSelectionEvent) {
        onEvent?(event)

        for continuation in streamContinuations.values {
            continuation.yield(event)
        }
    }
}
