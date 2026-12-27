import Foundation
import SpookyCoreBindings
import SpookyDomain
import Synchronization

// MARK: - DiffSelectionEvent

/// 补丁行选区引擎的增量事件。
public enum DiffSelectionEvent: Sendable, Equatable {
    /// 选区作用域或修订版本发生变化（切文件 / 切侧 / 重置）。
    case scopeChanged(scope: DiffSelectionScope?, revision: UUID)

    /// 单个块的已发布选中行数发生变化。
    case hunkSelectionPublished(address: DiffHunkAddress?, selectedLineIDs: Set<Int>)
}

// MARK: - DiffLineSelectionCore

/// 单个补丁块的无头逻辑行选区模型：薄桥接至 Rust ``FfiDiffLineSelection``，
/// 本地缓存选中集与行映射以零 FFI 开销响应高频绘制读取。
@MainActor
public final class DiffLineSelectionCore {
    /// 底层 Rust 单块行选区模型句柄。
    package let ffi: FfiDiffLineSelection

    /// 底层模型全局唯一标识。
    package let modelID: UInt64

    /// 当前用于立即绘制的选中逻辑行标识集合。
    public private(set) var selected: Set<Int>

    /// 松开鼠标或完成键盘 / 辅助功能动作后发布的块头计数。
    public private(set) var publishedCount: Int

    /// 范围起点（显示行序号，非补丁行标识）。
    public private(set) var anchor: Int? = nil

    /// 每个显示行对应的可选逻辑标识，上下文行为 `nil`。
    public private(set) var rows: [Int?]

    /// 范围切换后旧视图事件不能重新激活已退役模型。
    public private(set) var isActive: Bool

    /// 状态变化回调，供薄 `@Observable` 桥接层同步。
    public var onChange: (@MainActor () -> Void)? = nil

    /// 发布计数变化回调，供外层发出增量事件。
    public var onPublish: (@MainActor (Set<Int>) -> Void)? = nil

    /// 初始没有块内容，挂载时绑定显示映射。
    public convenience init() {
        self.init(ffi: FfiDiffLineSelection())
    }

    /// 包装已有 ``FfiDiffLineSelection`` 句柄，按需复用外部已取出的初始快照。
    package init(
        ffi: FfiDiffLineSelection,
        modelID: UInt64? = nil,
        rows: [Int?]? = nil,
        snapshot: FfiLineSelectionSnapshot? = nil
    ) {
        self.ffi = ffi
        // swiftformat:disable:next acronyms
        self.modelID = modelID ?? ffi.modelId()

        let resolvedRows = rows ?? ffi.rows().map { $0.map(Int.init) }
        let resolvedSnap = snapshot ?? ffi.snapshot()

        self.rows = resolvedRows
        selected = Set(resolvedSnap.selected.map(Int.init))
        publishedCount = Int(resolvedSnap.publishedCount)
        anchor = resolvedSnap.anchor.map(Int.init)
        isActive = resolvedSnap.isActive
    }

    /// 绑定当前块的显示映射，组合块没有可选行。
    public func bind(_ hunk: DiffHunk) {
        guard isActive else { return }

        let metas = hunk.lines.map {
            FfiDiffHunkLineMeta(
                id: Int64($0.id),
                prefix: $0.prefix,
                noNewline: $0.noNewline
            )
        }

        let result = ffi.bind(lines: metas, isCombined: hunk.combinedRanges != nil)

        guard result.changed else { return }

        rows = result.rows.map { $0.map(Int.init) }
        applySnapshot(result.snapshot)
        onChange?()
        onPublish?(selected)
    }

    /// 按下即修改当前选区，块头计数仍保持上次发布值。
    ///
    /// - Parameters:
    ///   - index: 按下的显示行序号。
    ///   - extending: 按住 ⇧ 时从范围起点扩选到这一行。
    ///   - side: 两栏视图里按下的一栏，扩选与随后的拖动按这一栏取范围；单栏为 `nil`，范围是连续的显示行。
    public func begin(at index: Int, extending: Bool, side: DiffHunkSegment.Side? = nil) {
        guard isActive, rows.indices.contains(index) else { return }

        let ffiSide = side.map(Self.toFFISide)
        let snap = ffi.begin(index: UInt64(index), extending: extending, side: ffiSide)

        guard rows[index] != nil else { return }

        applySnapshot(snap)
        onChange?()
    }

    /// 沿初始位置到当前位置累计处理，回拖不撤销已经改变的单位。
    public func drag(to index: Int) {
        guard isActive, rows.indices.contains(index) else { return }

        let snap = ffi.drag(index: UInt64(index))
        applySnapshot(snap)
        onChange?()
    }

    /// 鼠标松开才把逻辑单位数量发布给块头。
    public func end() {
        let snap = ffi.end()
        applySnapshot(snap)
        onChange?()
        onPublish?(selected)
    }

    /// Space 与辅助功能按下是完整的一次选择，立即发布。
    public func activate(at index: Int, extending: Bool = false) {
        guard isActive, rows.indices.contains(index), rows[index] != nil else { return }

        let snap = ffi.activate(index: UInt64(index), extending: extending)
        applySnapshot(snap)
        onChange?()
        onPublish?(selected)
    }

    /// 禁用时只结束临时拖动，不修改现有选择和范围起点。
    public func cancelDrag() {
        ffi.cancelDrag()
    }

    /// 清空本块选择与全部交互状态。
    public func clear() {
        let snap = ffi.clear()
        applySnapshot(snap)
        onChange?()
        onPublish?([])
    }

    /// 退出当前范围后清空并永久停止接收旧视图的事件。
    public func invalidate() {
        let snap = ffi.invalidate()
        applySnapshot(snap)
        onChange?()
        onPublish?([])
    }

    /// 由存储引擎同步通知本模型已被清空（Rust 侧已执行 `clear`）。
    package func applyClearedFromStore() {
        selected = []
        publishedCount = 0
        anchor = nil
        onChange?()
        onPublish?([])
    }

    /// 由存储引擎同步通知本模型已退役（Rust 侧已执行 `invalidate`）。
    package func applyInvalidatedFromStore() {
        selected = []
        publishedCount = 0
        anchor = nil
        isActive = false
        onChange?()
        onPublish?([])
    }

    /// 由存储引擎同步对齐复用后的状态；当块内容为空时清空本地行映射与选区缓存，避免残留旧状态。
    package func applyReconciledFromStore(isEmpty: Bool) {
        if isEmpty {
            let hadState = !rows.isEmpty || !selected.isEmpty || publishedCount != 0 || anchor != nil

            guard hadState else { return }

            rows = []
            selected = []
            publishedCount = 0
            anchor = nil
            onChange?()
            onPublish?([])
            return
        }

        let snap = ffi.snapshot()
        let nextSelected = Set(snap.selected.map(Int.init))
        let nextPublishedCount = Int(snap.publishedCount)
        let nextAnchor = snap.anchor.map(Int.init)
        let nextActive = snap.isActive

        let selectionChanged = selected != nextSelected
        let stateChanged =
            selectionChanged
                || publishedCount != nextPublishedCount
                || anchor != nextAnchor
                || isActive != nextActive

        guard stateChanged else { return }

        selected = nextSelected
        publishedCount = nextPublishedCount
        anchor = nextAnchor
        isActive = nextActive
        onChange?()

        if selectionChanged {
            onPublish?(selected)
        }
    }

    /// 同步 Rust 返回的选区快照到本地缓存字段。
    private func applySnapshot(_ snap: FfiLineSelectionSnapshot) {
        selected = Set(snap.selected.map(Int.init))
        publishedCount = Int(snap.publishedCount)
        anchor = snap.anchor.map(Int.init)
        isActive = snap.isActive
    }
}

// MARK: - DiffLineSelectionCore Private

extension DiffLineSelectionCore {
    /// 将两栏视图侧转为 ``FfiDiffHunkSide``。
    private static func toFFISide(_ side: DiffHunkSegment.Side) -> FfiDiffHunkSide {
        switch side {
        case .old: .old
        case .new: .new
        }
    }
}

// MARK: - DiffSelectionStoreCore

/// 会话当前文件和暂存侧的无头行选区存储：薄桥接至 Rust ``FfiDiffSelectionStore``，
/// 经紧凑二进制协议跨 FFI 对齐普通块并按 `modelID` 复用既有包装实例。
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

        /// 底层 FFI 目标记录。
        package let ffi: FfiDiffSelectionTarget
    }

    /// 底层 Rust 行选区存储引擎句柄。
    package let ffi: FfiDiffSelectionStore

    /// 当前作用域，切换后不恢复旧作用域的选择。
    public private(set) var scope: DiffSelectionScope? = nil

    /// 文件 / 侧 / 设置重置时更新，普通重载不重建整个视图树。
    public private(set) var revision: UUID

    /// 状态变更回调。
    public var onEvent: (@MainActor (DiffSelectionEvent) -> Void)? = nil

    /// Rust 事件订阅句柄。
    private let ffiSubscriptionID = Mutex<UInt64>(0)

    /// 按 `modelID` 缓存的活跃模型包装表，确保跨重载复用块时对象身份不变。
    private var modelsByID: [UInt64: DiffLineSelectionCore] = [:]

    /// 当前快照下各块地址对应的 `modelID`。
    private var addressToModelID: [DiffHunkAddress: UInt64] = [:]

    /// 异步事件流续体表。
    private var streamContinuations: [UUID: AsyncStream<DiffSelectionEvent>.Continuation] = [:]

    /// 创建无头行选区存储。
    public convenience init() {
        self.init(ffi: FfiDiffSelectionStore())
    }

    /// 包装已有 ``FfiDiffSelectionStore`` 句柄。
    package init(ffi: FfiDiffSelectionStore) {
        self.ffi = ffi
        scope = ffi.scope().map(EngineFFI.fromFFI)
        revision = UUID(uuidString: ffi.revision()) ?? UUID()

        let sink = DiffSelectionEventSinkBridge { [weak self] event in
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
        let retired = ffi.setScope(
            row: row.map(EngineFFI.toFFI),
            side: EngineFFI.toFFI(side)
        )
        retireModels(retired)
    }

    // swiftformat:disable acronyms

    /// 成功读取后按块原文字节指纹逐块匹配复用，重复原文仍各自保有独立模型。
    public func reconcile(_ diff: RepositoryDiff?) {
        let blob = Self.packHunks(diff)
        let knownIDSet = Set(modelsByID.keys)
        let knownIDs = Array(knownIDSet)
        let result = ffi.reconcilePacked(blob: blob, knownModelIds: knownIDs)

        retireModels(result.retiredModelIds)

        for item in result.newModels {
            let model = DiffLineSelectionCore(
                ffi: item.model,
                modelID: item.modelId,
                rows: item.rows.map { $0.map(Int.init) },
                snapshot: item.snapshot
            )
            modelsByID[item.modelId] = model
        }

        let active = Self.unpackActiveIndex(result.activePacked)
        addressToModelID = active

        var emptyHunkAddresses: Set<DiffHunkAddress> = []

        if let files = diff?.files {
            for file in files {
                for hunk in file.hunks where hunk.combinedRanges == nil && hunk.lines.isEmpty {
                    emptyHunkAddresses.insert(DiffHunkAddress(fileID: file.id, hunkID: hunk.id))
                }
            }
        }

        var syncedModelIDs: Set<UInt64> = []

        for (address, modelID) in active where knownIDSet.contains(modelID) && syncedModelIDs.insert(modelID).inserted {
            modelsByID[modelID]?.applyReconciledFromStore(isEmpty: emptyHunkAddresses.contains(address))
        }
    }

    /// 当前快照的普通块选区模型；组合 Diff 不进入可写选择路径。
    public func selection(file: Int, hunk: Int) -> DiffLineSelectionCore? {
        let address = DiffHunkAddress(fileID: file, hunkID: hunk)

        if let modelID = addressToModelID[address], let cached = modelsByID[modelID] {
            return cached
        }

        guard let ffiModel = ffi.selection(fileId: Int64(file), hunkId: Int64(hunk)) else {
            return nil
        }

        let modelID = ffiModel.modelId()

        if let existing = modelsByID[modelID] {
            addressToModelID[address] = modelID
            return existing
        }

        let created = DiffLineSelectionCore(ffi: ffiModel, modelID: modelID)
        modelsByID[modelID] = created
        addressToModelID[address] = modelID
        return created
    }

    /// 捕获本次确认真正执行后应清空的原文块。
    public func target(file: Int, hunk: Int) -> Target? {
        guard let ffiTarget = ffi.target(fileId: Int64(file), hunkId: Int64(hunk)) else {
            return nil
        }

        let model: DiffLineSelectionCore

        if let existing = modelsByID[ffiTarget.modelId] {
            model = existing
        } else if let ffiModel = ffi.selection(fileId: Int64(file), hunkId: Int64(hunk)) {
            let created = DiffLineSelectionCore(ffi: ffiModel, modelID: ffiTarget.modelId)
            modelsByID[ffiTarget.modelId] = created
            model = created
        } else {
            return nil
        }

        return Target(
            scope: EngineFFI.fromFFI(ffiTarget.scope),
            raw: ffiTarget.raw,
            selection: model,
            ffi: ffiTarget
        )
    }

    // swiftformat:enable acronyms

    /// 动作被接受后只清发起块；作用域切换或原文变化后的确认不影响新状态。
    public func clear(_ target: Target?) {
        guard let target else { return }

        if let clearedID = ffi.clearTarget(target: target.ffi) {
            modelsByID[clearedID]?.applyClearedFromStore()
        }
    }

    /// 设置重置时保留当前作用域，但退役全部旧模型与视图身份。
    public func reset() {
        let retired = ffi.reset()
        retireModels(retired)
    }

    /// 显式关闭并释放全部模型与事件流。
    public func close() {
        let subID = ffiSubscriptionID.withLock { id in
            let current = id
            id = 0
            return current
        }

        if subID != 0 {
            ffi.unsubscribe(id: subID)
        }

        let retired = ffi.close()
        retireModels(retired)
        scope = nil
        addressToModelID.removeAll()
        revision = UUID(uuidString: ffi.revision()) ?? UUID()

        emit(.scopeChanged(scope: nil, revision: revision))

        for continuation in streamContinuations.values {
            continuation.finish()
        }

        streamContinuations.removeAll()
    }

    /// 同步退役指定模型标识列表（由句柄切换或关闭触发时同样调用）。
    package func retireModels(_ retiredIDs: [UInt64]) {
        guard !retiredIDs.isEmpty else { return }

        for id in retiredIDs {
            if let model = modelsByID.removeValue(forKey: id) {
                model.applyInvalidatedFromStore()
            }
        }
    }

    /// 异步轮询或后台刷新完成后，在主线程同步拉取最新的选区作用域与修订号，防止乱序覆盖。
    package func syncFromFFIIfNeeded() {
        let nextScope = ffi.scope().map(EngineFFI.fromFFI)
        let nextRevision = UUID(uuidString: ffi.revision()) ?? revision

        guard scope != nextScope || revision != nextRevision else { return }

        scope = nextScope
        revision = nextRevision
        addressToModelID.removeAll()

        emit(.scopeChanged(scope: nextScope, revision: nextRevision))
    }

    /// 处理 Rust 选区引擎推送的增量事件，忽略已被更新修订号覆盖或重复应用的事件。
    private func handleFFIEvent(_ event: DiffSelectionEvent) {
        if case .scopeChanged(let nextScope, let nextRevision) = event {
            let currentFFIRevision = UUID(uuidString: ffi.revision())

            guard currentFFIRevision == nil || currentFFIRevision == nextRevision else {
                return
            }

            guard scope != nextScope || revision != nextRevision else {
                return
            }

            scope = nextScope
            revision = nextRevision
            addressToModelID.removeAll()
        }

        emit(event)
    }

    /// 向回调与流消费者广播选区增量事件。
    private func emit(_ event: DiffSelectionEvent) {
        onEvent?(event)

        for continuation in streamContinuations.values {
            continuation.yield(event)
        }
    }
}

// MARK: - Packed Binary Codec

extension DiffSelectionStoreCore {
    /// 将普通块打包为紧凑小端二进制协议供 `reconcile_packed` 消费。
    private static func packHunks(_ diff: RepositoryDiff?) -> Data {
        guard let files = diff?.files, !files.isEmpty else {
            return Data()
        }

        var normalHunks: [(fileID: Int64, hunk: DiffHunk)] = []
        var estimatedBytes = 4

        for file in files {
            for hunk in file.hunks where hunk.combinedRanges == nil {
                normalHunks.append((Int64(file.id), hunk))
                estimatedBytes += 24 + hunk.rawContent.count + hunk.lines.count * 8
            }
        }

        guard !normalHunks.isEmpty else {
            return Data()
        }

        var data = Data(count: estimatedBytes)

        data.withUnsafeMutableBytes { rawBuffer in
            guard let base = rawBuffer.baseAddress else { return }

            var offset = 0
            writeLE(UInt32(normalHunks.count), to: base, offset: &offset)

            for (fileID, hunk) in normalHunks {
                writePackedHunk(hunk, fileID: fileID, to: base, offset: &offset)
            }
        }

        return data
    }

    /// 将单个普通块按紧凑二进制布局写入预分配缓冲区。
    private static func writePackedHunk(
        _ hunk: DiffHunk,
        fileID: Int64,
        to base: UnsafeMutableRawPointer,
        offset: inout Int
    ) {
        writeLE(fileID, to: base, offset: &offset)
        writeLE(Int64(hunk.id), to: base, offset: &offset)
        writeLE(UInt32(hunk.rawContent.count), to: base, offset: &offset)
        writeLE(UInt32(hunk.lines.count), to: base, offset: &offset)

        if !hunk.rawContent.isEmpty {
            hunk.rawContent.withUnsafeBytes { src in
                guard let srcBase = src.baseAddress else { return }

                base.advanced(by: offset).copyMemory(from: srcBase, byteCount: src.count)
            }

            offset += hunk.rawContent.count
        }

        for line in hunk.lines {
            let packedLine = (
                UInt64(UInt32(bitPattern: Int32(truncatingIfNeeded: line.id)))
                    | (UInt64(line.prefix) << 32)
                    | (UInt64(line.noNewline ? 1 : 0) << 40)
            ).littleEndian

            withUnsafeBytes(of: packedLine) { src in
                guard let srcBase = src.baseAddress else { return }

                base.advanced(by: offset).copyMemory(from: srcBase, byteCount: 8)
            }

            offset += 8
        }
    }

    /// 将小端定长整数写入缓冲区当前偏移并前移偏移量。
    private static func writeLE(
        _ value: some FixedWidthInteger,
        to base: UnsafeMutableRawPointer,
        offset: inout Int
    ) {
        let littleEndian = value.littleEndian

        withUnsafeBytes(of: littleEndian) { src in
            guard let srcBase = src.baseAddress else { return }

            base.advanced(by: offset).copyMemory(from: srcBase, byteCount: src.count)
        }

        offset += MemoryLayout.size(ofValue: littleEndian)
    }

    /// 解析 Rust 返回的 24 字节 / 块激活索引表。
    private static func unpackActiveIndex(_ data: Data) -> [DiffHunkAddress: UInt64] {
        let entrySize = 24
        let count = data.count / entrySize
        var map: [DiffHunkAddress: UInt64] = [:]
        map.reserveCapacity(count)

        data.withUnsafeBytes { rawBuffer in
            for idx in 0 ..< count {
                let base = idx * entrySize
                let fileID = Int64(littleEndian: rawBuffer.loadUnaligned(fromByteOffset: base, as: Int64.self))
                let hunkID = Int64(littleEndian: rawBuffer.loadUnaligned(fromByteOffset: base + 8, as: Int64.self))
                let modelID = UInt64(littleEndian: rawBuffer.loadUnaligned(fromByteOffset: base + 16, as: UInt64.self))
                map[DiffHunkAddress(fileID: Int(fileID), hunkID: Int(hunkID))] = modelID
            }
        }

        return map
    }
}

// MARK: - DiffSelectionEventSinkBridge

/// 将 Rust ``FfiDiffSelectionEventSink`` 回调安全转发至 `@MainActor`。
private final class DiffSelectionEventSinkBridge: FfiDiffSelectionEventSink, Sendable {
    /// 主线程事件处理器。
    private let handler: @MainActor @Sendable (DiffSelectionEvent) -> Void

    /// 创建桥接监听器。
    init(handler: @escaping @MainActor @Sendable (DiffSelectionEvent) -> Void) {
        self.handler = handler
    }

    /// 接收 Rust 选区事件并安全派发至主线程。
    func onEvent(event: FfiDiffSelectionEvent) {
        let mapped: DiffSelectionEvent =
            switch event {
            case .scopeChanged(let scope, let revision):
                .scopeChanged(
                    scope: scope.map(EngineFFI.fromFFI),
                    revision: UUID(uuidString: revision) ?? UUID()
                )

            case .hunkSelectionPublished(let address, let selectedLineIDs):
                .hunkSelectionPublished(
                    address: EngineFFI.fromFFI(address),
                    selectedLineIDs: Set(selectedLineIDs.map(Int.init))
                )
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
