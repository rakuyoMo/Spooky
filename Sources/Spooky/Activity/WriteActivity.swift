import Foundation
import SpookyMacAdapters

// MARK: - ActivityEvent

/// 写操作执行期间交给 Activity 的事件，与 Git 输出走同一个流，先后不乱。
enum ActivityEvent: Sendable {
    /// 追加到当前记录的输出。
    case output(GitOutputEvent)

    /// 当前记录换成这个结构化状态。
    case status(ActivityStatus)

    /// 追加一条结构化日志说明。
    case note(ActivityLogNote, isError: Bool = false, leadingNewline: Bool = false, trailingNewline: Bool = false)

    /// 开始连接下一个对象，另起一条 Remote 记录。
    case next(ActivityTarget)
}

// MARK: - WriteContext

/// 本次写操作的活动事件入口与快照撤销步骤，排队、重试与重做各用执行时的上下文。
struct WriteContext: Sendable {
    /// 发送输出、状态、结构化说明或下一条活动记录。
    let send: @Sendable (ActivityEvent) -> Void

    /// 按快照记录撤销时，用它标记已完成的步骤。
    var steps: UndoSteps?

    /// Git 输出与步骤变化沿同一条事件流按发生顺序到达窗口。
    func receive(_ event: GitOutputEvent) {
        send(.output(event))
    }
}

// MARK: - WriteActivity

/// 一次写操作的 Activity 记录：一般只有一条；获取全部远端时每个远端一条，同步的拉取与推送各一条。
@MainActor
final class WriteActivity {
    /// 记录所在的列表。
    private let activities: RepositoryActivities

    /// 写操作所在的仓库。
    private let repository: RepositoryLocation

    /// 结构化操作描述符，另起的记录沿用。
    private let operation: OperationDescriptor

    /// 正在写入的记录；写操作结束时由 `finish()` 收尾最后一条。
    private(set) var current: RepositoryActivity

    /// 写操作的取消入口，另起记录时交给新的一条。
    var cancel: (() -> Void)? = nil {
        didSet { current.cancel = cancel }
    }

    /// 建立第一条记录并插进列表；排过队的写操作接着用等待中的记录，从开始执行的时刻计时。
    ///
    /// - Parameters:
    ///   - activities: 记录所在的列表。
    ///   - repository: 写操作所在的仓库。
    ///   - operation: 结构化操作描述符。
    ///   - target: 连接的对象；不连接远端的写操作为 nil，记在 Repository 页。
    ///   - waiting: 排队期间列出的等待中的记录；立即执行的写操作为 nil。
    init(
        activities: RepositoryActivities,
        repository: RepositoryLocation,
        operation: OperationDescriptor,
        target: ActivityTarget?,
        waiting: RepositoryActivity? = nil
    ) {
        self.activities = activities
        self.repository = repository
        self.operation = operation

        guard let waiting else {
            current = RepositoryActivity(repository: repository, operation: operation, target: target)
            activities.insert(current)
            return
        }

        waiting.status = .running
        waiting.started = Date()
        current = waiting
    }

    /// 按事件追加输出、换状态、附加结构化说明或另起一条记录。
    func receive(_ event: ActivityEvent) {
        switch event {
        case .output(let output):
            current.append(output)

        case .status(let status):
            current.status = status

        case .note(let note, let isError, let leadingNewline, let trailingNewline):
            current.appendNote(
                note,
                isError: isError,
                leadingNewline: leadingNewline,
                trailingNewline: trailingNewline
            )

        case .next(let target):
            begin(target)
        }
    }

    /// 输出收完后结束最后一条记录；Remote 记录这时写进本机。
    func finish() {
        activities.finish(current)
    }
}

// MARK: - Private

extension WriteActivity {
    /// 开始连接下一个对象：当前记录还没有远端名时补上，否则把它记为完成，另起一条。
    ///
    /// 记在 Repository 页的写操作（如储藏后重试的同步）不分条；与当前记录相同的对象不另起。
    private func begin(_ target: ActivityTarget) {
        guard current.kind == .remote, current.target != target else {
            return
        }

        guard current.target?.remote != nil else {
            current.target = target
            return
        }

        current.status = .finished
        activities.finish(current)

        current = RepositoryActivity(repository: repository, operation: operation, target: target)
        current.cancel = cancel
        activities.insert(current)
    }
}
