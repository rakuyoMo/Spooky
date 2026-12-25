import Foundation
import Observation
import SpookyDomain
import SpookyServices

// MARK: - DiffSelectionStore

/// 补丁行选区存储的 `@Observable` UI 桥接层：按原文字节指纹复用算法委托给无头 `DiffSelectionStoreCore`。
@MainActor
@Observable
final class DiffSelectionStore {
    /// 仓库由所属会话区分，存储只记录当前文件行与暂存侧。
    typealias Scope = DiffSelectionScope

    /// 延迟确认捕获的块身份，模型实例阻止切走再切回后清掉新选区。
    typealias Target = DiffSelectionStoreCore.Target

    /// 底层无头选区存储。
    @ObservationIgnored
    let core: DiffSelectionStoreCore

    /// 当前范围，切换后不会恢复旧范围的选择。
    private(set) var scope: Scope? = nil

    /// 文件 / 侧 / 设置重置时更新，普通重载不重建整个文本区。
    private(set) var revision: UUID

    /// 按无头选区实例标识缓存的 UI 包装对象，确保按指纹复用同一块时包装对象身份不变。
    @ObservationIgnored
    private var wrappers: [ObjectIdentifier: DiffLineSelection] = [:]

    /// 创建补丁行选区桥接存储，默认使用独立的无头选区存储。
    ///
    /// - Parameter core: 无头行选区存储实例。
    init(core: DiffSelectionStoreCore = DiffSelectionStoreCore()) {
        self.core = core
        scope = core.scope
        revision = core.revision

        core.onEvent = { [weak self] event in
            if case .scopeChanged(let nextScope, let nextRevision) = event {
                self?.scope = nextScope
                self?.revision = nextRevision
                self?.wrappers.removeAll()
            }
        }
    }

    /// 切换到当前文件 / 侧，退役旧视图仍可能持有的模型。
    func setScope(_ row: StatusRowID?, side: DiffSide) {
        core.setScope(row, side: side)
    }

    /// 成功读取后按原文字节逐块匹配，重复原文仍各自保有独立的模型。
    func reconcile(_ diff: RepositoryDiff?) {
        core.reconcile(diff)

        let files = diff?.files ?? []
        let hunkCount = files.reduce(0) { total, file in
            total + file.hunks.count
        }
        var active: [ObjectIdentifier: DiffLineSelection] = [:]
        active.reserveCapacity(hunkCount)

        for file in files {
            for hunk in file.hunks where hunk.combinedRanges == nil {
                guard let model = core.selection(file: file.id, hunk: hunk.id) else {
                    continue
                }

                let key = ObjectIdentifier(model)
                active[key] = wrappers[key] ?? DiffLineSelection(core: model)
            }
        }

        wrappers = active
    }

    /// 当前快照的普通块；组合 Diff 不进入可写选择路径。
    func selection(file: Int, hunk: Int) -> DiffLineSelection? {
        guard let model = core.selection(file: file, hunk: hunk) else {
            return nil
        }

        let key = ObjectIdentifier(model)

        if let existing = wrappers[key] {
            return existing
        }

        let wrapper = DiffLineSelection(core: model)
        wrappers[key] = wrapper
        return wrapper
    }

    /// 捕获本次确认真正执行后应清空的原文块。
    func target(file: Int, hunk: Int) -> Target? {
        core.target(file: file, hunk: hunk)
    }

    /// 动作被接受后只清发起块；范围切换或原文变化后的确认不影响新状态。
    func clear(_ target: Target?) {
        core.clear(target)
    }

    /// 设置重置时保留当前范围，但退役全部旧模型和视图身份。
    func reset() {
        core.reset()
        wrappers.removeAll()
    }
}
