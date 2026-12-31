import CoreGraphics
import Foundation

// MARK: - ChangesetSlotID

/// 变更集文档视图中参与纵向堆叠与锚点追踪的槽位标识。
enum ChangesetSlotID: Hashable, Sendable {
    /// 变更集顶部的元信息与摘要区域。
    case header

    /// 按路径唯一标识的单个变更文件行。
    case file(String)
}

// MARK: - ChangesetSlotFrame

/// 单个槽位在翻转文档坐标系中的纵向位置与高度。
struct ChangesetSlotFrame: Equatable, Sendable {
    /// 槽位标识。
    let id: ChangesetSlotID

    /// 槽位顶边在文档中的 Y 坐标。
    let minY: CGFloat

    /// 槽位总高度（文件行包含底部分隔线）。
    let height: CGFloat

    /// 槽位底边在文档中的 Y 坐标。
    var maxY: CGFloat {
        minY + height
    }

    /// 若该槽位对应文件行，返回其文件路径；头部槽位返回 `nil`。
    var filePath: String? {
        if case .file(let path) = id {
            return path
        }

        return nil
    }
}

// MARK: - ChangesetScrollAnchor

/// 布局变更前捕获的视口滚动锚点与纯值补偿算法。
struct ChangesetScrollAnchor: Equatable, Sendable {
    /// 触发滚动偏移补偿的最小位移阈值（pt），过滤亚像素抖动。
    static let compensationThreshold: CGFloat = 0.5

    /// 作为屏幕位置基准的槽位标识。
    let id: ChangesetSlotID

    /// 布局重排前该槽位顶边在文档中的 Y 坐标。
    let oldMinY: CGFloat

    /// 按重排前的旧帧几何与当前视口范围捕获滚动锚点。
    ///
    /// - Parameters:
    ///   - frames: 重排前的全部槽位纵向几何，按自上而下顺序排列。
    ///   - visibleTop: 当前视口顶边在文档中的 Y 坐标。
    ///   - visibleHeight: 当前视口高度。
    ///   - explicitTogglePath: 用户本轮主动点击切换展开 / 收起的文件路径；跨越视口顶边时直接锚定自身，避免展开顶边行反向跳出屏幕。
    /// - Returns: 捕获到的锚点；无有效帧或视口高度非正时返回 `nil`。
    static func capture(
        frames: [ChangesetSlotFrame],
        visibleTop: CGFloat,
        visibleHeight: CGFloat,
        explicitTogglePath: String? = nil
    ) -> Self? {
        guard !frames.isEmpty, visibleHeight > 0 else {
            return nil
        }

        let visibleBottom = visibleTop + visibleHeight

        // 用户主动点击跨越视口顶边的行时，锚定该行自身以保持点击标题栏不动并自然向下展开。
        if
            let explicitTogglePath,
            let toggled = frames.first(where: { $0.id == .file(explicitTogglePath) }),
            toggled.minY < visibleTop,
            toggled.maxY > visibleTop
        {
            return Self(id: toggled.id, oldMinY: toggled.minY)
        }

        // 优先选取首个顶边落在视口内的条目：其上方任意行或跨顶边行增高都会被精确补偿，
        // 而条目自身及下方行展开时其 `minY` 不变，自然向下延展。
        if let firstVisible = frames.first(where: { $0.minY >= visibleTop && $0.minY < visibleBottom }) {
            return Self(id: firstVisible.id, oldMinY: firstVisible.minY)
        }

        // 单个超高条目跨满整个视口时锚定该条目自身：其偏移仅反映上方行高度变化，
        // 对本条目内部高度变化恒为 0，与 `DiffSideBySideBlock` 内部锚线完全互斥。
        if let spanning = frames.first(where: { $0.minY < visibleTop && $0.maxY >= visibleBottom }) {
            return Self(id: spanning.id, oldMinY: spanning.minY)
        }

        if let overlapping = frames.last(where: { $0.maxY > visibleTop && $0.minY < visibleBottom }) {
            return Self(id: overlapping.id, oldMinY: overlapping.minY)
        }

        return nil
    }

    /// 计算重排后需施加到 `NSClipView.bounds.origin.y` 的原子滚动补偿位移。
    ///
    /// - Parameters:
    ///   - anchor: 重排前捕获的滚动锚点。
    ///   - newFrames: 重排后的全部槽位纵向几何。
    ///   - threshold: 忽略亚像素抖动的最小绝对位移阈值。
    /// - Returns: 需叠加到滚动顶边 Y 的补偿量；位移不足阈值或锚点已不存在时返回 `0`。
    static func compensationDelta(
        anchor: Self,
        newFrames: [ChangesetSlotFrame],
        threshold: CGFloat = compensationThreshold
    ) -> CGFloat {
        guard let updated = newFrames.first(where: { $0.id == anchor.id }) else {
            return 0
        }

        let delta = updated.minY - anchor.oldMinY
        return abs(delta) >= threshold ? delta : 0
    }

    /// 将期望的视口顶边纵坐标夹紧至文档总高允许的实际可达滚动区间 `[0, max(0, totalHeight - visibleHeight)]`。
    ///
    /// - Parameters:
    ///   - proposedTop: 按当前视口与锚点补偿算出的期望顶边纵坐标。
    ///   - frames: 当前文档的全部槽位纵向几何。
    ///   - visibleHeight: 当前视口高度。
    /// - Returns: 夹紧到可达滚动区间内的视口顶边纵坐标。
    static func clampedVisibleTop(
        _ proposedTop: CGFloat,
        frames: [ChangesetSlotFrame],
        visibleHeight: CGFloat
    ) -> CGFloat {
        let clampedHeight = max(0, visibleHeight)
        let totalHeight = frames.last?.maxY ?? 0
        let documentHeight = max(totalHeight, clampedHeight)
        let maxOriginY = max(0, documentHeight - clampedHeight)

        return min(max(0, proposedTop), maxOriginY)
    }

    /// 判断 `scrollIdentity` 变化是否要求清空高度记忆并将滚动位置归零。
    ///
    /// - Parameters:
    ///   - previousIdentity: 上一次生效的滚动身份。
    ///   - newIdentity: 本次更新的滚动身份。
    /// - Returns: 身份实际切换为不同对象时返回 `true`；同一身份后台刷新或均未指定身份时返回 `false`。
    static func shouldResetScroll(
        previousIdentity: AnyHashable?,
        newIdentity: AnyHashable?
    ) -> Bool {
        guard let previousIdentity else {
            return false
        }

        return previousIdentity != newIdentity
    }

    /// 计算文件行标题栏完整落在当前视口内的文件路径集合，供键盘导航判断最小滚动。
    ///
    /// - Parameters:
    ///   - frames: 当前全部槽位纵向几何。
    ///   - visibleTop: 视口顶边 Y 坐标。
    ///   - visibleHeight: 视口高度。
    ///   - headerHeight: 单个文件行标题栏高度（默认 30 pt）。
    /// - Returns: 标题栏完整可见的文件路径集合。
    static func visibleHeaderPaths(
        frames: [ChangesetSlotFrame],
        visibleTop: CGFloat,
        visibleHeight: CGFloat,
        headerHeight: CGFloat = 30
    ) -> Set<String> {
        guard visibleHeight > 0 else {
            return []
        }

        let visibleBottom = visibleTop + visibleHeight
        var result = Set<String>()

        for frame in frames {
            guard let path = frame.filePath else {
                continue
            }

            let headerTop = frame.minY
            let headerBottom = frame.minY + min(headerHeight, frame.height)

            if headerTop >= visibleTop - 0.5, headerBottom <= visibleBottom + 0.5 {
                result.insert(path)
            }
        }

        return result
    }
}

// MARK: - ChangesetMountPlan

/// 单次视口评估生成的三区挂载、卸载与调度优先级计划。
struct ChangesetMountPlan: Equatable, Sendable {
    /// Zone 1 内尚未挂载、须当帧同步挂载的文件路径（按自上而下顺序）。
    let syncMountPaths: [String]

    /// Zone 2 内尚未挂载、可按时间预算分批预载的文件路径（按距视口中心由近及远顺序）。
    let preloadMountPaths: [String]

    /// 超出 Zone 3 或超出展开行软上限且未被焦点锁定的待卸载路径。
    let unmountPaths: [String]

    /// 当前视口内可见的展开文件路径（按自上而下顺序），供调度器最高优派发。
    let visibleExpandedPaths: [String]

    /// Zone 2 内除视口外可见的展开文件路径（按距视口中心由近及远顺序），供调度器次优派发。
    let overscanExpandedPaths: [String]
}

// MARK: - ChangesetViewportZones

/// 基于视口纵坐标推导的三区迟滞挂载范围与展开行数量软上限规划器。
struct ChangesetViewportZones: Equatable, Sendable {
    /// Zone 1（同步可见区）在视口上下外扩的缓冲边距。
    static let syncMargin: CGFloat = 150

    /// Zone 2（增量预载区）在视口上下外扩的最小缓冲边距。
    static let preloadMinMargin: CGFloat = 800

    /// Zone 3（迟滞保留区）在视口上下外扩的最小缓冲边距。
    static let retentionMinMargin: CGFloat = 1600

    /// 在屏允许常驻的已挂载展开行软上限（超过时卸载 Zone 1 外最远行）。
    static let maxMountedExpandedRows = 24

    /// 当前视口精确可见区间。
    let visibleRange: ClosedRange<CGFloat>

    /// Zone 1 同步挂载区间。
    let syncRange: ClosedRange<CGFloat>

    /// Zone 2 增量预载区间。
    let preloadRange: ClosedRange<CGFloat>

    /// Zone 3 迟滞保留区间。
    let retentionRange: ClosedRange<CGFloat>

    /// 当前视口中心纵坐标。
    let visibleMidY: CGFloat

    /// 根据视口顶边与高度构建三区范围。
    ///
    /// - Parameters:
    ///   - visibleTop: 视口顶边 Y 坐标。
    ///   - visibleHeight: 视口高度。
    init(visibleTop: CGFloat, visibleHeight: CGFloat) {
        let clampedHeight = max(0, visibleHeight)
        let visibleBottom = visibleTop + clampedHeight
        let preloadMargin = max(Self.preloadMinMargin, clampedHeight)
        let retentionMargin = max(Self.retentionMinMargin, 2 * clampedHeight)

        visibleRange = visibleTop ... visibleBottom
        syncRange = (visibleTop - Self.syncMargin) ... (visibleBottom + Self.syncMargin)
        preloadRange = (visibleTop - preloadMargin) ... (visibleBottom + preloadMargin)
        retentionRange = (visibleTop - retentionMargin) ... (visibleBottom + retentionMargin)
        visibleMidY = visibleTop + clampedHeight / 2
    }

    /// 结合当前槽位几何、展开集合、已挂载集合与第一响应者锁定集合生成三区执行计划。
    ///
    /// - Parameters:
    ///   - frames: 全部槽位的当前纵向几何。
    ///   - expandedPaths: 当前展开的文件路径集合。
    ///   - mountedPaths: 当前已挂载宿主的路径集合。
    ///   - lockedPaths: 包含当前第一响应者、禁止卸载的路径集合。
    ///   - maxExpandedRows: 允许保留的最大已挂载展开行数。
    func plan(
        frames: [ChangesetSlotFrame],
        expandedPaths: Set<String>,
        mountedPaths: Set<String>,
        lockedPaths: Set<String>,
        maxExpandedRows: Int = maxMountedExpandedRows
    ) -> ChangesetMountPlan {
        var syncMountPaths: [String] = []
        var preloadCandidates: [(path: String, distance: CGFloat)] = []
        var visibleExpandedPaths: [String] = []
        var overscanExpandedCandidates: [(path: String, distance: CGFloat)] = []
        var frameByPath: [String: ChangesetSlotFrame] = [:]

        for frame in frames {
            guard let path = frame.filePath else {
                continue
            }

            frameByPath[path] = frame
            let inSync = intersects(frame, range: syncRange)
            let inPreload = intersects(frame, range: preloadRange)
            let dist = distanceToViewportCenter(frame)

            if inSync {
                if !mountedPaths.contains(path) {
                    syncMountPaths.append(path)
                }
            } else if inPreload, !mountedPaths.contains(path) {
                preloadCandidates.append((path, dist))
            }

            if expandedPaths.contains(path) {
                if intersects(frame, range: visibleRange) {
                    visibleExpandedPaths.append(path)
                } else if inPreload {
                    overscanExpandedCandidates.append((path, dist))
                }
            }
        }

        let preloadMountPaths = preloadCandidates
            .sorted { $0.distance < $1.distance }
            .map(\.path)

        let overscanExpandedPaths = overscanExpandedCandidates
            .sorted { $0.distance < $1.distance }
            .map(\.path)

        let unmountPaths = computeUnmountPaths(
            frameByPath: frameByPath,
            expandedPaths: expandedPaths,
            mountedPaths: mountedPaths,
            syncMountPaths: syncMountPaths,
            lockedPaths: lockedPaths,
            maxExpandedRows: maxExpandedRows
        )

        return ChangesetMountPlan(
            syncMountPaths: syncMountPaths,
            preloadMountPaths: preloadMountPaths,
            unmountPaths: unmountPaths,
            visibleExpandedPaths: visibleExpandedPaths,
            overscanExpandedPaths: overscanExpandedPaths
        )
    }
}

// MARK: - Private

extension ChangesetViewportZones {
    /// 计算移出 Zone 3 或超出展开行软上限的待卸载路径，始终保护 Zone 1 与焦点锁定路径。
    private func computeUnmountPaths(
        frameByPath: [String: ChangesetSlotFrame],
        expandedPaths: Set<String>,
        mountedPaths: Set<String>,
        syncMountPaths: [String],
        lockedPaths: Set<String>,
        maxExpandedRows: Int
    ) -> [String] {
        var toUnmount = Set<String>()

        for path in mountedPaths {
            guard let frame = frameByPath[path] else {
                toUnmount.insert(path)
                continue
            }

            if !intersects(frame, range: retentionRange), !lockedPaths.contains(path) {
                toUnmount.insert(path)
            }
        }

        // 统计本轮同步挂载后剩余的已挂载展开行总数；若超过软上限，从距视口最远且不在 Zone 1 / 锁定集的展开行起淘汰。
        let remainingMounted = mountedPaths.subtracting(toUnmount).union(syncMountPaths)
        let mountedExpandedCount = remainingMounted.filter { expandedPaths.contains($0) }.count

        if mountedExpandedCount > maxExpandedRows {
            let excess = mountedExpandedCount - maxExpandedRows
            let evictable = mountedPaths
                .subtracting(toUnmount)
                .filter { path in
                    guard
                        expandedPaths.contains(path),
                        !lockedPaths.contains(path),
                        let frame = frameByPath[path]
                    else {
                        return false
                    }

                    return !intersects(frame, range: syncRange)
                }
                .sorted { lhs, rhs in
                    let leftDist = frameByPath[lhs].map(distanceToViewportCenter) ?? 0
                    let rightDist = frameByPath[rhs].map(distanceToViewportCenter) ?? 0
                    return leftDist > rightDist
                }

            for path in evictable.prefix(excess) {
                toUnmount.insert(path)
            }
        }

        return toUnmount.sorted()
    }

    /// 判断槽位区间是否与目标纵向区间存在真实重叠（半开区间语义，排除仅边缘相切）。
    private func intersects(_ frame: ChangesetSlotFrame, range: ClosedRange<CGFloat>) -> Bool {
        if frame.height <= 0 {
            return frame.minY >= range.lowerBound && frame.minY <= range.upperBound
        }

        return frame.maxY > range.lowerBound && frame.minY < range.upperBound
    }

    /// 计算槽位中点距当前视口中心的纵向距离。
    private func distanceToViewportCenter(_ frame: ChangesetSlotFrame) -> CGFloat {
        abs((frame.minY + frame.maxY) / 2 - visibleMidY)
    }
}
