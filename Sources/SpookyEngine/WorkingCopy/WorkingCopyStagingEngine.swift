import Foundation
import SpookyDomain

// MARK: - WorkingCopyStagingEvent

/// 工作区乐观暂存状态机的增量事件。
public enum WorkingCopyStagingEvent: Sendable, Equatable {
    /// 暂存阶段或受影响行的勾选覆盖表发生变化。
    case changed(phase: StagingPhase, overrides: [StatusRowID: Bool])
}

// MARK: - WorkingCopyStagingEngine

/// 无头工作区乐观暂存状态机：管理勾选框临时状态（`overrides`）、排队合并（`queued`）与失败 / 取消回滚，
/// 不依赖 `Observation` 或进程执行器。
@MainActor
public final class WorkingCopyStagingEngine {
    /// 单次暂存请求：目标条目集合与目标暂存态。
    public struct Request: Sendable, Equatable {
        /// 受影响的状态条目。
        public let entries: [StatusEntry]

        /// true 为暂存，false 为取消暂存。
        public let staged: Bool

        /// 创建暂存请求。
        public init(entries: [StatusEntry], staged: Bool) {
            self.entries = entries
            self.staged = staged
        }
    }

    /// 当前暂存写操作阶段。
    public private(set) var phase = StagingPhase.idle

    /// 点击勾选框后的临时目标状态，刷新或取消后撤回。
    public private(set) var overrides: [StatusRowID: Bool] = [:]

    /// 暂存排队或执行期间合并进来的后续请求，在同一次写操作中顺序执行。
    public private(set) var queued: [Request] = []

    /// 增量状态变更回调。
    public var onChange: (@MainActor (WorkingCopyStagingEvent) -> Void)? = nil

    /// 异步事件流续体表。
    private var streamContinuations: [UUID: AsyncStream<WorkingCopyStagingEvent>.Continuation] = [:]

    /// 是否正在执行暂存写操作。
    public var isRunning: Bool { phase == .running }

    /// 创建无头暂存状态机。
    public init() { }

    /// 返回乐观暂存增量事件流。
    public func events() -> AsyncStream<WorkingCopyStagingEvent> {
        let id = UUID()
        let (stream, continuation) = AsyncStream<WorkingCopyStagingEvent>.makeStream()
        streamContinuations[id] = continuation
        continuation.onTermination = { [weak self] _ in
            Task { @MainActor [weak self] in
                self?.streamContinuations.removeValue(forKey: id)
            }
        }
        return stream
    }

    /// 受理一次暂存请求：若已有暂存排队或执行中则合并进队列并返回 false（调用方无需重复入写队列）；
    /// 否则进入 `.waiting` 并返回 true（调用方将其提交至写队列）。
    ///
    /// - Parameters:
    ///   - entries: 要切换暂存态的条目。
    ///   - staged: 目标暂存态。
    ///   - canWrite: 仓库当前是否允许写入。
    /// - Returns: 是否需要发起新的写队列任务。
    public func submit(_ entries: [StatusEntry], staged: Bool, canWrite: Bool) -> Bool {
        guard !entries.isEmpty else {
            return false
        }

        let targets = entries.map { (StatusRowID(path: $0.path, kind: $0.kind), staged) }

        // 暂存排队或执行中：受影响行先显示目标态，请求并入当前批处理
        if phase != .idle {
            overrides.merge(targets) { $1 }
            queued.append(Request(entries: entries, staged: staged))
            notify()
            return false
        }

        guard canWrite else {
            return false
        }

        overrides = Dictionary(uniqueKeysWithValues: targets)
        phase = .waiting
        notify()
        return true
    }

    /// 写队列开始执行暂存批次。
    public func markStarted() {
        phase = .running
        notify()
    }

    /// 取出下一条合并进来的暂存请求；队列为空时回到 `.idle`。
    public func dequeueNext() -> Request? {
        guard !queued.isEmpty else {
            phase = .idle
            notify()
            return nil
        }

        return queued.removeFirst()
    }

    /// 写操作在队列中被取消或跳过：撤回所有临时状态并丢弃后续排队请求。
    public func withdraw() {
        phase = .idle
        queued = []
        overrides = [:]
        notify()
    }

    /// 暂存执行失败或取消：结束执行态并丢弃未执行的合并请求。
    public func failOrCancel() {
        phase = .idle
        queued = []
        notify()
    }

    /// 刷新成功或失败时撤回临时覆盖；处于 `.waiting` 排队中时保留临时显示态。
    public func dropOverridesIfNotWaiting() {
        guard phase != .waiting else {
            return
        }

        guard !overrides.isEmpty else {
            return
        }

        overrides = [:]
        notify()
    }

    /// 某行当前是否正被暂存覆盖锁定，锁定期间该行禁用而其它行仍可勾选。
    public func isRowBusy(_ id: StatusRowID) -> Bool {
        overrides[id] != nil
    }

    /// 返回某行在列表里应显示的勾选状态（优先临时覆盖，其次 Git 状态）。
    public func displayedStaged(for entry: StatusEntry) -> Bool {
        let id = StatusRowID(path: entry.path, kind: entry.kind)
        return overrides[id] ?? (entry.staged != nil && entry.kind != .conflicted)
    }

    /// 清空状态并关闭所有事件流。
    public func close() {
        phase = .idle
        queued = []
        overrides = [:]

        for continuation in streamContinuations.values {
            continuation.finish()
        }

        streamContinuations.removeAll()
    }

    /// 广播最新暂存阶段与覆盖映射。
    private func notify() {
        let event = WorkingCopyStagingEvent.changed(phase: phase, overrides: overrides)
        onChange?(event)

        for continuation in streamContinuations.values {
            continuation.yield(event)
        }
    }
}
