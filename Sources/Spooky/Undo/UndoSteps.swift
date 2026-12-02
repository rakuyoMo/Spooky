import SpookyMacAdapters
import Synchronization

// MARK: - UndoSteps

/// 按快照记录撤销的写操作在执行中对撤销记录的说明：先做完的部分单独记一步，或按实际结果改写最后一步的操作描述符。
///
/// 经写操作上下文交给操作；写操作不按快照记录撤销时为 nil。
final class UndoSteps: Sendable {
    /// 先做完、单独记一步的部分。
    struct Mark: Sendable {
        /// 这一步的结构化操作描述符。
        let operation: OperationDescriptor

        /// 做完这一步后的仓库状态；读不到时为 nil，整个操作按不能撤销处理。
        let state: RepositoryState?

        /// 做完这一步时移进废纸篓的项数：此前的项属于这一步与更早的步。
        let trashed: Int
    }

    /// 单独记下的部分，按先后排列。
    private let storedMarks = Mutex<[Mark]>([])

    /// 最后一步改写后的操作描述符。
    private let storedOperation = Mutex<OperationDescriptor?>(nil)

    /// 单独记下的部分，按先后排列。
    var marks: [Mark] {
        storedMarks.withLock { $0 }
    }

    /// 最后一步改写后的操作描述符；没有改写时为 nil，用写操作本身的描述符。
    var operation: OperationDescriptor? {
        storedOperation.withLock { $0 }
    }

    /// 把到此为止的改动单独记成指定操作描述符的一步。
    func mark(_ operation: OperationDescriptor, runner: GitRunner) async {
        let state = try? await RepositoryUndo(runner: runner).capture()
        let trashed = runner.trashLog?.items.count ?? 0

        storedMarks.withLock { $0.append(Mark(operation: operation, state: state, trashed: trashed)) }
    }

    /// 按实际结果改写最后一步的操作描述符，如多选删除只删掉一部分时按删掉的个数命名。
    func rename(_ operation: OperationDescriptor) {
        storedOperation.withLock { $0 = operation }
    }
}
