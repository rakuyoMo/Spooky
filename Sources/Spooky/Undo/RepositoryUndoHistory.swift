import Foundation
import Observation
import SpookyDomain
import SpookyEngine
import SpookyMacAdapters

// MARK: - UndoRecording

/// 写操作与撤销记录的关系，由发起写操作的地方声明。
enum UndoRecording {
    /// 记下操作前后的仓库状态；操作改动了仓库、又能安全恢复时可以撤销与重做。
    case reversible

    /// 与 ``reversible`` 相同地记下前后状态；撤销时工作区有已跟踪文件的改动，先询问是否储藏。重置使用。
    case reversibleAskingToStash

    /// 由操作自己给出反向操作，用于快照记不住的内容，如远端设置、assume-unchanged 标记、Git LFS 的启用、
    /// 远端上发布与改名的引用，以及子模块的结构与本地设置。
    ///
    /// 闭包在操作之前执行，读出撤销要用的内容：返回反向操作时，操作成功后记一条；
    /// 返回 nil 表示这次操作不改动要撤销的内容，不碰撤销记录；抛出表示这次操作撤销不了，成功后按 ``irreversible`` 处理。
    case inverse(@Sendable (GitRunner) async throws -> UndoInverse?)

    /// 不能撤销，如删除远端引用或改动提交身份的操作：成功后清空本仓库的撤销记录，菜单说明上一个操作不能撤销。
    case irreversible

    /// 不碰撤销记录：获取、拉取、推送这类与远端之间的传输，自动获取，以及撤销与重做本身；
    /// 更早的记录在恢复前核对仓库状态，不需要这些操作挡住。
    case unrecorded
}

// MARK: - UndoInverse

/// 操作自己给出的反向操作。
struct UndoInverse: Sendable {
    /// 撤销要连接远端时记在 Activity 的 Remote 页的对象；为 nil 时记在 Repository 页。
    var target: ActivityTarget? = nil

    /// 原操作推送新建的远端引用，如发布的分支与标签：原操作结束后按 ``PushLog`` 里这个引用的结果登记，
    /// 新建了它才记一条，已是最新时不碰撤销记录，更新了远端已有的引用时按不能撤销处理。为 nil 时照常登记。
    var pushedReference: (remote: String, reference: String)? = nil

    /// 收集原操作移进废纸篓的项，撤销时据此移回：原操作在它之下执行，有的项废纸篓命令没有报告位置时按不能撤销处理。
    /// 为 nil 时不收集。
    var trashLog: TrashLog? = nil

    /// 撤销放弃的进行中操作，如停在冲突上的合并：仓库停在这个操作上时撤销不算忙碌。为 nil 时进行中的操作挡住撤销。
    var abortedOperation: RepositoryOperationState? = nil

    /// 撤销时执行，输出经第二个参数送进 Activity：先核对前提，仓库已不是操作后的样子时抛出
    /// ``RepositoryUndoError/repositoryChanged``，不做任何改动。
    let undo: @Sendable (GitRunner, WriteContext) async throws -> Void

    /// 重做时代替原操作执行，如复用撤销时留下的子模块 Git 目录重新添加；为 nil 时再执行一次原操作。
    var redo: (@Sendable (GitRunner, WriteContext) async throws -> Void)? = nil

    /// 撤销成功后需执行的结构化窗口状态调整；为 nil 时不调整。
    var afterUndo: PostUndoEffect? = nil

    /// 重做成功后需执行的结构化窗口状态调整；为 nil 时不调整。
    var afterRedo: PostUndoEffect? = nil
}

// MARK: - RepositoryUndoEntry

/// 一次可撤销的写操作：结构化操作描述符与撤销、重做的办法。
struct RepositoryUndoEntry: Identifiable, Sendable {
    /// 撤销与重做的办法。
    enum Change: Sendable {
        /// 操作前后的仓库状态与操作移进废纸篓的项：撤销回到操作前，重做回到操作后；废纸篓里的项撤销时移回原处，重做时重新移进废纸篓。
        case snapshot(before: RepositoryState, after: RepositoryState, trashed: [TrashedItem])

        /// 操作自己给出的反向操作：撤销时执行它；重做时再执行一次准备与原操作（反向操作带着专门的重做时用它代替原操作），
        /// 换上新读出的反向操作。
        ///
        /// `target` 是原操作记在 Activity 的 Remote 页的对象，重做时同样记在那里；为 nil 时记在 Repository 页。
        case inverse(
            prepare: @Sendable (GitRunner) async throws -> UndoInverse?,
            action: @Sendable (GitRunner, WriteContext) async throws -> Void,
            target: ActivityTarget?,
            inverse: UndoInverse
        )
    }

    /// 在撤销栈与重做栈之间移动时用来找回同一项。
    let id: UUID

    /// 结构化操作描述符，菜单由表现层渲染为 “Undo <名称>”。
    let operation: OperationDescriptor

    /// 撤销与重做的办法。
    let change: Change

    /// 撤销时工作区有已跟踪文件的改动，先询问是否储藏。
    var asksToStash: Bool

    /// 创建一条可撤销记录。
    init(
        id: UUID = UUID(),
        operation: OperationDescriptor,
        change: Change,
        asksToStash: Bool = false
    ) {
        self.id = id
        self.operation = operation
        self.change = change
        self.asksToStash = asksToStash
    }

    /// 从无头撤销栈记录还原。
    init(_ record: UndoStackRecord<Change>) {
        id = record.id
        operation = record.operation
        change = record.payload
        asksToStash = record.asksToStash
    }
}

// MARK: - RepositoryUndoHistory

/// 一个仓库撤销与重做栈的 `@Observable` UI 桥接层：栈状态机规则委托给无头 `UndoHistoryEngine`。
@MainActor
@Observable
final class RepositoryUndoHistory {
    /// 底层无头撤销栈引擎。
    @ObservationIgnored
    let core = UndoHistoryEngine<RepositoryUndoEntry.Change>()

    /// 可以撤销的操作，最近的在最后。
    private(set) var undoEntries: [RepositoryUndoEntry] = []

    /// 撤销过、可以重做的操作，最近撤销的在最后。
    private(set) var redoEntries: [RepositoryUndoEntry] = []

    /// 上一个写操作不能撤销时它的结构化操作描述符；记下新的可撤销操作后清除。
    private(set) var irreversibleOperation: OperationDescriptor? = nil

    /// 创建撤销历史桥接实例。
    init() {
        core.onChange = { [weak self] _ in
            self?.syncFromCore()
        }
    }

    /// 记下一次可撤销的操作；新的操作让之前撤销过的操作不能再重做。
    func record(_ entry: RepositoryUndoEntry) {
        core.record(UndoStackRecord(
            id: entry.id,
            operation: entry.operation,
            payload: entry.change,
            asksToStash: entry.asksToStash
        ))
    }

    /// 记下一次不能撤销的操作：之前的记录不再能按顺序回退，全部清空。
    func recordIrreversible(_ operation: OperationDescriptor) {
        core.recordIrreversible(operation)
    }

    /// 撤销完成：这一项移到重做栈。
    func finishUndo(_ entry: RepositoryUndoEntry) {
        core.finishUndo(id: entry.id)
    }

    /// 重做完成：这一项带着重做后的撤销办法回到撤销栈，如重新移进废纸篓后的位置、新读出的反向操作。
    ///
    /// - Parameter change: 重做后的撤销办法；为 nil 时这次重做没有改动要撤销的内容，这一项不再回到撤销栈。
    func finishRedo(_ entry: RepositoryUndoEntry, change: RepositoryUndoEntry.Change?) {
        core.finishRedo(id: entry.id, payload: change)
    }

    /// 将无头引擎的栈内容同步到 `@Observable` 属性。
    private func syncFromCore() {
        undoEntries = core.undoEntries.map(RepositoryUndoEntry.init)
        redoEntries = core.redoEntries.map(RepositoryUndoEntry.init)
        irreversibleOperation = core.irreversibleOperation
    }
}
