import SpookyMacAdapters
import SpookyServices

// MARK: - UndoSteps

/// 按快照记录撤销的写操作在执行中对撤销记录的说明：先做完的部分单独记一步，或按实际结果改写最后一步的操作描述符。
///
/// 经写操作上下文交给操作；写操作不按快照记录撤销时为 nil。
final class UndoSteps: Sendable {
    /// 底层无头分步记录器。
    let core = HeadlessUndoSteps()

    /// 单独记下的部分，按先后排列。
    var marks: [HeadlessUndoSteps.Mark] {
        core.marks()
    }

    /// 最后一步改写后的操作描述符；没有改写时为 nil，用写操作本身的描述符。
    var operation: OperationDescriptor? {
        core.renamedOperation()
    }

    /// 把到此为止的改动单独记成指定操作描述符的一步。
    func mark(_ operation: OperationDescriptor, runner: GitRunner) async {
        await core.mark(operation, runner: runner)
    }

    /// 按实际结果改写最后一步的操作描述符，如多选删除只删掉一部分时按删掉的个数命名。
    func rename(_ operation: OperationDescriptor) {
        core.rename(operation)
    }
}
