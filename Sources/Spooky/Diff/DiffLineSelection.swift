import Observation
import SpookyDomain
import SpookyEngine

// MARK: - DiffLineSelection

/// 单个补丁块逻辑行选区的 `@Observable` UI 桥接层：交互与状态机规则委托给无头 `DiffLineSelectionCore`。
@MainActor
@Observable
final class DiffLineSelection {
    /// 底层无头选区模型。
    @ObservationIgnored
    let core: DiffLineSelectionCore

    /// 当前用于立即绘制的选区。
    private(set) var selected: Set<Int>

    /// 松开鼠标或完成键盘 / 辅助功能动作后发布的块头计数。
    private(set) var publishedCount: Int

    /// 范围起点是显示行序号，不是补丁行标识。
    private(set) var anchor: Int? = nil

    /// 每个显示行对应的可选逻辑标识，上下文为 nil。
    private(set) var rows: [Int?]

    /// 范围切换后旧视图的事件不能重新激活已退役的模型。
    private(set) var isActive: Bool

    /// 包装一个无头块选区模型。
    init(core: DiffLineSelectionCore = DiffLineSelectionCore()) {
        self.core = core
        selected = core.selected
        publishedCount = core.publishedCount
        anchor = core.anchor
        rows = core.rows
        isActive = core.isActive

        core.onChange = { [weak self] in
            self?.syncFromCore()
        }
    }

    /// 绑定当前块的显示映射，组合块没有可选行。
    func bind(_ hunk: DiffHunk) {
        core.bind(hunk)
    }

    /// 按下即修改当前选区，块头计数仍保持上次发布值；`side` 是两栏视图里按下的一栏，单栏为 nil。
    func begin(at index: Int, extending: Bool, side: DiffSideBySideRow.Side? = nil) {
        core.begin(at: index, extending: extending, side: side)
    }

    /// 沿初始位置到当前位置累计处理，回拖不撤销已经改变的单位。
    func drag(to index: Int) {
        core.drag(to: index)
    }

    /// 鼠标松开才把逻辑单位数量发布给块头。
    func end() {
        core.end()
    }

    /// Space 与辅助功能按下是完整的一次选择，立即发布。
    func activate(at index: Int, extending: Bool = false) {
        core.activate(at: index, extending: extending)
    }

    /// 禁用时只结束临时拖动，不修改现有选择和范围起点。
    func cancelDrag() {
        core.cancelDrag()
    }

    /// 清空本块选择与全部交互状态。
    func clear() {
        core.clear()
    }

    /// 退出当前范围后清空并永久停止接收旧视图的事件。
    func invalidate() {
        core.invalidate()
    }

    /// 将底层无头选区状态同步到 `@Observable` 属性。
    private func syncFromCore() {
        selected = core.selected
        publishedCount = core.publishedCount
        anchor = core.anchor
        rows = core.rows
        isActive = core.isActive
    }
}
