import Foundation

// MARK: - ChangesetDiffScheduler

/// 变更集单文件补丁读取调度器：以有界并发按视口可见、近邻预载与距视口中心距离优先派发，
/// 并在队列内部原子持有待排请求载荷与重复入队合并规则，避免批量展开时离屏文件阻塞视口补丁加载。
@MainActor
final class ChangesetDiffScheduler<Request> {
    /// 同一时刻允许并发执行的最大补丁读取数。
    let maxConcurrent: Int

    /// 启动单个路径补丁读取的回调；返回 `true` 表示异步任务已启动并将通过 ``finish(_:token:)`` 归还槽位。
    var onLaunch: ((String, Request, UInt64) -> Bool)? = nil

    /// 合并同一路径尚未派发前多次入队载荷的策略。
    private let mergeRequest: (Request, Request) -> Request

    /// 已排队的待读路径（去重，保留原始入队顺序作无视口场景与平局回退）。
    private var pending: [String] = []

    /// 已排队的待读路径与其请求载荷映射，同时提供 O(1) 存在性查询与原子出队。
    private var pendingRequests: [String: Request] = [:]

    /// 单点展开或重试等需插队到最前的路径集合。
    private var urgentSet = Set<String>()

    /// 正在执行的路径及其派发代际令牌，用于隔离已取消旧任务的迟到回收。
    private var inFlight: [String: UInt64] = [:]

    /// 当前视口内展开文件的顺序。
    private var visibleOrder: [String] = []

    /// 当前预加载区内展开文件的顺序（按距视口中心由近及远）。
    private var overscanOrder: [String] = []

    /// 当前变更集完整文件列表顺序，用于计算离屏待读项距视口中心的下标距离。
    private var fileOrder: [String] = []

    /// `fileOrder` 中各路径首次出现的下标查找表，仅在文件顺序变化时重建。
    private var fileOrderIndex: [String: Int] = [:]

    /// 单调递增的派发令牌计数器。
    private var nextToken: UInt64 = 0

    /// 当前等待派发的路径快照。
    var pendingPaths: [String] {
        pending
    }

    /// 当前占用并发槽位的路径集合。
    var inFlightPaths: Set<String> {
        Set(inFlight.keys)
    }

    /// 创建变更集补丁调度器。
    ///
    /// - Parameters:
    ///   - maxConcurrent: 最大并发执行槽位数，默认 4，至少为 1。
    ///   - merge: 同一路径重复排队时的载荷合并规则。
    ///   - onLaunch: 启动单路径异步读取的回调。
    init(
        maxConcurrent: Int = 4,
        merge: @escaping (Request, Request) -> Request,
        onLaunch: ((String, Request, UInt64) -> Bool)? = nil
    ) {
        self.maxConcurrent = max(1, maxConcurrent)
        mergeRequest = merge
        self.onLaunch = onLaunch
    }

    /// 查询指定路径当前排队中的请求载荷（仅尚未派发时存在）。
    ///
    /// - Parameter path: 文件路径。
    func pendingRequest(for path: String) -> Request? {
        pendingRequests[path]
    }

    /// 将一批带载荷的路径加入调度队列并尽量填满空闲并发槽位；
    /// 已在执行槽中的路径直接跳过且不写入任何待排载荷。
    ///
    /// - Parameters:
    ///   - items: 需要读取补丁的文件路径与请求载荷列表。
    ///   - immediate: 为 `true` 时插入队首并标记为高优（适用于用户单点展开、大文件放行或重试）。
    func enqueue(_ items: [(path: String, request: Request)], immediate: Bool = false) {
        guard !items.isEmpty else {
            return
        }

        if immediate {
            // 倒序前插以保持多个高优路径之间的相对先后。
            for item in items.reversed() {
                guard inFlight[item.path] == nil else {
                    continue
                }

                if let existing = pendingRequests[item.path] {
                    pendingRequests[item.path] = mergeRequest(existing, item.request)
                    pending.removeAll { $0 == item.path }
                } else {
                    pendingRequests[item.path] = item.request
                }

                pending.insert(item.path, at: 0)
                urgentSet.insert(item.path)
            }
        } else {
            for item in items {
                guard inFlight[item.path] == nil else {
                    continue
                }

                if let existing = pendingRequests[item.path] {
                    pendingRequests[item.path] = mergeRequest(existing, item.request)
                } else {
                    pendingRequests[item.path] = item.request
                    pending.append(item.path)
                }
            }
        }

        drain()
    }

    /// 更新当前视口与近邻预加载区优先级；仅影响后续尚未派发的排队项。
    ///
    /// - Parameters:
    ///   - visible: 当前视口内可见的展开文件路径。
    ///   - overscan: 近邻预加载区内的展开文件路径。
    ///   - fileOrder: 当前变更集完整文件列表顺序。
    func updatePriority(visible: [String], overscan: [String], fileOrder: [String]) {
        visibleOrder = visible
        overscanOrder = overscan

        if self.fileOrder != fileOrder {
            self.fileOrder = fileOrder
            rebuildFileOrderIndex()
        }

        drain()
    }

    /// 将尚未开始执行的单个路径及其待排载荷移出等待队列（例如用户折叠了该文件）。
    ///
    /// - Parameter path: 要移出队列的文件路径。
    func cancelPending(_ path: String) {
        guard pendingRequests.removeValue(forKey: path) != nil else {
            return
        }

        urgentSet.remove(path)
        pending.removeAll { $0 == path }
    }

    /// 批量将尚未开始执行的路径及其待排载荷移出等待队列。
    ///
    /// - Parameter paths: 要移出队列的路径集合。
    func cancelPending(_ paths: some Sequence<String>) {
        let targets = Set(paths)

        guard !targets.isEmpty else {
            return
        }

        var removedAny = false

        for path in targets where pendingRequests.removeValue(forKey: path) != nil {
            removedAny = true
        }

        guard removedAny else {
            return
        }

        urgentSet.subtract(targets)
        pending.removeAll { targets.contains($0) }
    }

    /// 主动释放某个正在执行路径的槽位，供强制重启（如大 Diff 放行或刷新重读）前清理旧代际记录。
    ///
    /// - Parameter path: 正在执行且已被调用方取消的路径。
    func cancelInFlight(_ path: String) {
        inFlight.removeValue(forKey: path)
    }

    /// 异步读取结束时归还并发槽位并立即派发下一优先路径；代际令牌不匹配的迟到回收会被忽略。
    ///
    /// - Parameters:
    ///   - path: 完成读取的文件路径。
    ///   - token: 派发时分配的代际令牌。
    func finish(_ path: String, token: UInt64) {
        guard inFlight[path] == token else {
            return
        }

        inFlight.removeValue(forKey: path)
        drain()
    }

    /// 清空全部等待项、待排载荷与在途令牌，用于切换提交、关闭、挂起或全量重读。
    ///
    /// - Parameter preservingPriority: 为 `true` 时保留当前视口、预载区与文件顺序（用于同一变更集挂起或重载 Diff 选项）；
    ///   默认 `false` 时一并清空旧变更集的优先级记忆。
    func reset(preservingPriority: Bool = false) {
        pending.removeAll()
        pendingRequests.removeAll()
        urgentSet.removeAll()
        inFlight.removeAll()

        if !preservingPriority {
            visibleOrder.removeAll()
            overscanOrder.removeAll()
            fileOrder.removeAll()
            fileOrderIndex.removeAll()
        }

        nextToken &+= 1
    }

    /// 按优先级持续派发待读路径，直至占满并发上限或队列排空。
    func drain() {
        while inFlight.count < maxConcurrent, let next = popNext() {
            nextToken &+= 1
            let token = nextToken
            inFlight[next.path] = token

            let started = onLaunch?(next.path, next.request, token) ?? false

            if !started, inFlight[next.path] == token {
                inFlight.removeValue(forKey: next.path)
            }
        }
    }
}

// MARK: - Void Request Convenience

extension ChangesetDiffScheduler where Request == Void {
    /// 创建无附加请求载荷的调度器。
    ///
    /// - Parameters:
    ///   - maxConcurrent: 最大并发执行槽位数，默认 4，至少为 1。
    ///   - onLaunch: 启动单路径异步读取的回调。
    convenience init(
        maxConcurrent: Int = 4,
        onLaunch: ((String, UInt64) -> Bool)? = nil
    ) {
        self.init(
            maxConcurrent: maxConcurrent,
            merge: { _, _ in () },
            onLaunch: onLaunch.map { launch in
                { path, _, token in launch(path, token) }
            }
        )
    }

    /// 将一批无附加载荷的路径加入调度队列并尽量填满空闲并发槽位。
    ///
    /// - Parameters:
    ///   - paths: 需要读取补丁的文件路径列表。
    ///   - immediate: 为 `true` 时插入队首并标记为高优。
    func enqueue(_ paths: [String], immediate: Bool = false) {
        enqueue(paths.map { (path: $0, request: ()) }, immediate: immediate)
    }
}

// MARK: - Private

extension ChangesetDiffScheduler {
    /// 按 “高优插队 → 视口可见 → 近邻预载 → 距视口中心最近 → 原序排空” 弹出下一个待读路径与其请求载荷。
    private func popNext() -> (path: String, request: Request)? {
        guard !pending.isEmpty else {
            return nil
        }

        let selected = nextUrgentPath()
            ?? visibleOrder.first(where: { pendingRequests[$0] != nil })
            ?? overscanOrder.first(where: { pendingRequests[$0] != nil })
            ?? nearestToViewportCenterPath()
            ?? pending.first

        guard let path = selected, let request = pendingRequests.removeValue(forKey: path) else {
            return nil
        }

        urgentSet.remove(path)

        if let index = pending.firstIndex(of: path) {
            pending.remove(at: index)
        }

        return (path, request)
    }

    /// 返回队首起第一个标记为高优的待读路径。
    private func nextUrgentPath() -> String? {
        guard !urgentSet.isEmpty else {
            return nil
        }

        return pending.first(where: { urgentSet.contains($0) })
    }

    /// 按当前 `fileOrder` 重建路径首次出现下标查找表。
    private func rebuildFileOrderIndex() {
        fileOrderIndex.removeAll(keepingCapacity: true)
        fileOrderIndex.reserveCapacity(fileOrder.count)

        for (index, path) in fileOrder.enumerated() where fileOrderIndex[path] == nil {
            fileOrderIndex[path] = index
        }
    }

    /// 当已上报视口范围且存在完整文件顺序时，选取距视口中心下标最近的离屏待读路径。
    private func nearestToViewportCenterPath() -> String? {
        let viewportPaths = visibleOrder.isEmpty ? overscanOrder : visibleOrder

        guard !viewportPaths.isEmpty, !fileOrderIndex.isEmpty else {
            return nil
        }

        let anchorIndices = viewportPaths.compactMap { fileOrderIndex[$0] }

        guard let minIndex = anchorIndices.min(), let maxIndex = anchorIndices.max() else {
            return nil
        }

        let center = Double(minIndex + maxIndex) / 2.0
        var bestPath: String? = nil
        var bestDistance = Double.infinity

        for path in pending {
            guard let index = fileOrderIndex[path] else {
                continue
            }

            let distance = abs(Double(index) - center)

            if distance < bestDistance {
                bestDistance = distance
                bestPath = path
            }
        }

        return bestPath
    }
}
