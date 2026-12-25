import Foundation
import SpookyCoreBindings
import SpookyDomain
import Synchronization

// MARK: - WorkingCopyStagingEvent

/// 工作区乐观暂存状态机的增量事件。
public enum WorkingCopyStagingEvent: Sendable, Equatable {
    /// 暂存阶段或受影响行的勾选覆盖表发生变化。
    case changed(phase: StagingPhase, overrides: [StatusRowID: Bool])
}

// MARK: - WorkingCopyStagingEngine

/// 无头工作区乐观暂存状态机：薄桥接至 Rust ``FfiWorkingCopyStagingEngine``，
/// 管理勾选框临时状态（`overrides`）、排队合并（`queued`）与失败 / 取消回滚。
@MainActor
public final class WorkingCopyStagingEngine {
    /// 单次暂存请求：目标条目集合与目标暂存态。
    public struct Request: Sendable, Equatable {
        /// 受影响的状态条目。
        public let entries: [StatusEntry]

        /// `true` 为暂存，`false` 为取消暂存。
        public let staged: Bool

        /// 创建暂存请求。
        public init(entries: [StatusEntry], staged: Bool) {
            self.entries = entries
            self.staged = staged
        }
    }

    /// 底层 Rust 乐观暂存状态机句柄。
    package let ffi: FfiWorkingCopyStagingEngine

    /// 当前暂存写操作阶段。
    public private(set) var phase: StagingPhase

    /// 点击勾选框后的临时目标状态，刷新或取消后撤回。
    public private(set) var overrides: [StatusRowID: Bool]

    /// 暂存排队或执行期间合并进来的后续请求，在同一次写操作中顺序执行。
    public var queued: [Request] {
        ffi.queued().map {
            Request(entries: $0.entries.map(EngineFFI.fromFFI), staged: $0.staged)
        }
    }

    /// 增量状态变更回调。
    public var onChange: (@MainActor (WorkingCopyStagingEvent) -> Void)? = nil

    /// Rust 事件订阅句柄。
    private let ffiSubscriptionID = Mutex<UInt64>(0)

    /// 异步事件流续体表。
    private var streamContinuations: [UUID: AsyncStream<WorkingCopyStagingEvent>.Continuation] = [:]

    /// 是否正在执行暂存写操作。
    public var isRunning: Bool {
        phase == .running
    }

    /// 创建无头暂存状态机。
    public convenience init() {
        self.init(ffi: FfiWorkingCopyStagingEngine())
    }

    /// 包装已有 ``FfiWorkingCopyStagingEngine`` 句柄。
    package init(ffi: FfiWorkingCopyStagingEngine) {
        self.ffi = ffi
        let initial = ffi.snapshot()
        phase = EngineFFI.fromFFI(initial.phase)
        overrides = Self.convertOverrides(initial.overrides)

        let sink = StagingEventSinkBridge { [weak self] event in
            self?.handleFFIEvent(event)
        }

        let subID = ffi.subscribe(sink: sink)
        ffiSubscriptionID.withLock { $0 = subID }
    }

    deinit {
        let subID = ffiSubscriptionID.withLock { $0 }

        if subID != 0 {
            ffi.unsubscribe(id: subID)
        }
    }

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

    /// 受理一次暂存请求：若已有暂存排队或执行中则合并进队列并返回 `false`；
    /// 否则进入 `.waiting` 并返回 `true`。
    public func submit(_ entries: [StatusEntry], staged: Bool, canWrite: Bool) -> Bool {
        ffi.submit(
            entries: entries.map(EngineFFI.toFFI),
            staged: staged,
            canWrite: canWrite
        )
    }

    /// 写队列开始执行暂存批次。
    public func markStarted() {
        ffi.markStarted()
    }

    /// 取出下一条合并进来的暂存请求；队列为空时回到 `.idle`。
    public func dequeueNext() -> Request? {
        guard let next = ffi.dequeueNext() else {
            return nil
        }

        return Request(entries: next.entries.map(EngineFFI.fromFFI), staged: next.staged)
    }

    /// 写操作在队列中被取消或跳过：撤回所有临时状态并丢弃后续排队请求。
    public func withdraw() {
        ffi.withdraw()
    }

    /// 暂存执行失败或取消：结束执行态并丢弃未执行的合并请求。
    public func failOrCancel() {
        ffi.failOrCancel()
    }

    /// 刷新成功或失败时撤回临时覆盖；处于 `.waiting` 排队中时保留临时显示态。
    public func dropOverridesIfNotWaiting() {
        ffi.dropOverridesIfNotWaiting()
    }

    /// 某行当前是否正被暂存覆盖锁定，锁定期间该行禁用而其它行仍可勾选。
    public func isRowBusy(_ id: StatusRowID) -> Bool {
        overrides[id] != nil
    }

    /// 返回某行在列表里应显示的勾选状态（优先临时覆盖，其次 Git 状态）。
    public func displayedStaged(for entry: StatusEntry) -> Bool {
        let id = StatusRowID(path: entry.path, kind: entry.kind)

        if let overrideStaged = overrides[id] {
            return overrideStaged
        }

        return entry.staged != nil && entry.kind != .conflicted
    }

    /// 计算一组状态条目的三态勾选框状态（`1` 为全选，`0` 为未选，`-1` 为混合）。
    public func checkboxState(for entries: [StatusEntry]) -> Int {
        var stageableCount = 0
        var allOn = true
        var allOff = true

        for entry in entries {
            guard entry.kind != .unchanged, entry.kind != .ignored else {
                continue
            }

            stageableCount += 1

            let id = StatusRowID(path: entry.path, kind: entry.kind)
            let value: Int

            if let overrideStaged = overrides[id] {
                value = overrideStaged ? 1 : 0
            } else if entry.kind == .tracked, entry.staged != nil {
                let hasUnstaged = entry.unstaged != nil
                value = hasUnstaged ? -1 : 1
            } else {
                value = 0
            }

            if value != 1 {
                allOn = false
            }

            if value != 0 {
                allOff = false
            }

            if !allOn, !allOff {
                return -1
            }
        }

        if stageableCount == 0 || allOff {
            return 0
        }

        return allOn ? 1 : -1
    }

    /// 清空状态并关闭所有事件流。
    public func close() {
        let subID = ffiSubscriptionID.withLock { id in
            let current = id
            id = 0
            return current
        }

        if subID != 0 {
            ffi.unsubscribe(id: subID)
        }

        ffi.close()
        phase = .idle
        overrides = [:]

        for continuation in streamContinuations.values {
            continuation.finish()
        }

        streamContinuations.removeAll()
    }

    /// 同步处理 Rust 乐观暂存状态机推送的增量事件。
    private func handleFFIEvent(_ event: WorkingCopyStagingEvent) {
        if case .changed(let nextPhase, let nextOverrides) = event {
            phase = nextPhase
            overrides = nextOverrides
        }

        onChange?(event)

        for continuation in streamContinuations.values {
            continuation.yield(event)
        }
    }
}

// MARK: - Private Helpers

extension WorkingCopyStagingEngine {
    /// 将 Rust FFI 勾选覆盖映射转为 Swift 字典。
    // swiftformat:disable:next acronyms
    private static func convertOverrides(_ raw: [FfiStatusRowId: Bool]) -> [StatusRowID: Bool] {
        var mapped: [StatusRowID: Bool] = [:]
        mapped.reserveCapacity(raw.count)

        for (row, staged) in raw {
            mapped[EngineFFI.fromFFI(row)] = staged
        }

        return mapped
    }
}

// MARK: - StagingEventSinkBridge

/// 将 Rust ``FfiWorkingCopyStagingEventSink`` 回调安全转发至 `@MainActor`。
private final class StagingEventSinkBridge: FfiWorkingCopyStagingEventSink, Sendable {
    /// 主线程增量事件处理器。
    private let handler: @MainActor @Sendable (WorkingCopyStagingEvent) -> Void

    /// 创建桥接监听器。
    init(handler: @escaping @MainActor @Sendable (WorkingCopyStagingEvent) -> Void) {
        self.handler = handler
    }

    /// 接收 Rust 暂存事件并按线程情况同步或异步派发至主线程。
    func onEvent(event: FfiWorkingCopyStagingEvent) {
        let mapped: WorkingCopyStagingEvent

        switch event {
        case .changed(let phase, let overrides):
            var dict: [StatusRowID: Bool] = [:]
            dict.reserveCapacity(overrides.count)

            for (row, staged) in overrides {
                dict[EngineFFI.fromFFI(row)] = staged
            }

            mapped = .changed(phase: EngineFFI.fromFFI(phase), overrides: dict)
        }

        if Thread.isMainThread {
            MainActor.assumeIsolated {
                handler(mapped)
            }
        } else {
            Task { @MainActor [handler] in
                handler(mapped)
            }
        }
    }
}
