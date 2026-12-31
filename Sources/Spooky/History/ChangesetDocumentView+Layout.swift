import AppKit
import SpookyDomain
import SwiftUI

// MARK: - Layout & Viewport Mounting

extension ChangesetDocumentView {
    /// 在单次布局帧内同步完成：锚点捕获、脏槽重测、Zone 1 同步挂载、Zone 3 迟滞卸载、
    /// 帧位重排与 `NSClipView` 原子滚动偏移补偿，并安排 Zone 2 分批预载与优先级上报。
    override func layout() {
        super.layout()

        guard !isLayingOut, let configuration else {
            return
        }

        let width = currentViewportWidth()

        guard width > 0 else {
            return
        }

        isLayingOut = true
        defer { isLayingOut = false }

        let visibleRect = currentVisibleRect()
        let widthChanged = lastLaidOutWidth > 0 && abs(width - lastLaidOutWidth) >= 0.5

        if widthChanged {
            dirtyHeader = true
            dirtyPaths.formUnion(rowHosts.keys)
        }

        lastLaidOutWidth = width

        let anchor = hasCompletedInitialLayout
            ? ChangesetScrollAnchor.capture(
                frames: slotFrames,
                visibleTop: visibleRect.minY,
                visibleHeight: visibleRect.height,
                explicitTogglePath: activeUserTogglePath
            )
            : nil

        applyPendingPreloadHeights()
        var newlyMountedHosts: [SizeObservingHostingView<AnyView>] = []

        if let host = ensureHeaderHost(configuration: configuration, width: width) {
            newlyMountedHosts.append(host)
        }

        if dirtyHeader {
            measureHeader(width: width, configuration: configuration)
            dirtyHeader = false
        }

        measureDirtyRows(width: width, configuration: configuration)

        var pass = performMountAndCommitPass(
            anchor: anchor,
            visibleRect: visibleRect,
            width: width,
            configuration: configuration,
            newlyMountedHosts: newlyMountedHosts
        )

        // 若文档收缩或滚动夹紧修正后的实际可达视口顶边与规划顶边仍有偏差，当帧按实际视口补齐挂载。
        let actualVisibleRect = currentVisibleRect()
        let actualClampedTop = ChangesetScrollAnchor.clampedVisibleTop(
            actualVisibleRect.minY,
            frames: slotFrames,
            visibleHeight: actualVisibleRect.height
        )

        if abs(actualClampedTop - pass.plannedVisibleTop) >= ChangesetScrollAnchor.compensationThreshold {
            pass = performMountAndCommitPass(
                anchor: nil,
                visibleRect: actualVisibleRect,
                width: width,
                configuration: configuration,
                newlyMountedHosts: []
            )
        }

        updatePreloadQueue(pass.plan.preloadMountPaths)
        reportPriorities(
            visible: pass.plan.visibleExpandedPaths,
            overscan: pass.plan.overscanExpandedPaths,
            callback: configuration.onPriorityChange
        )
    }

    /// 返回当前可用视口宽度。
    func currentViewportWidth() -> CGFloat {
        if let clipView = enclosingScrollView?.contentView, clipView.bounds.width > 0 {
            return clipView.bounds.width
        }

        return bounds.width
    }

    /// 返回当前视口在文档坐标系中的可见区域。
    func currentVisibleRect() -> NSRect {
        if let scrollView = enclosingScrollView {
            let rect = scrollView.documentVisibleRect

            if rect.width > 0 || rect.height > 0 {
                return rect
            }

            return scrollView.contentView.bounds
        }

        return bounds
    }

    /// 返回包含当前窗口第一响应者的文件路径集合，保护正在交互或输入的行不被卸载。
    func lockedResponderPaths() -> Set<String> {
        guard let responder = window?.firstResponder as? NSView else {
            return []
        }

        var locked = Set<String>()

        for (path, host) in rowHosts where responder === host || responder.isDescendant(of: host) {
            locked.insert(path)
        }

        return locked
    }

    /// 滚动位置由外部滚动改变时（非本类原子补偿期间），清除主动点击标记并触发三区刷新。
    @objc
    func handleScrollBoundsChanged(_: Notification) {
        guard !isAdjustingScrollOrigin else {
            return
        }

        activeUserTogglePath = nil
        needsLayout = true
    }

    /// 外层滚动视口尺寸改变时触发重测与锚点保位。
    @objc
    func handleViewportFrameChanged(_: Notification) {
        guard !isLayingOut else {
            return
        }

        needsLayout = true
    }
}

// MARK: - Private Layout Helpers

extension ChangesetDocumentView {
    /// 将 Zone 2 预载阶段已完成测量的暂存高度合入高度记忆表。
    private func applyPendingPreloadHeights() {
        guard !pendingPreloadHeights.isEmpty else {
            return
        }

        for (path, measured) in pendingPreloadHeights {
            var memory = measuredHeights[path] ?? ChangesetRowHeightMemory()
            memory.record(height: measured.height, isExpanded: measured.isExpanded)
            measuredHeights[path] = memory
        }

        pendingPreloadHeights.removeAll()
    }

    /// 确保头部托管视图已创建并挂入文档视图树；若本次新建则返回该宿主以便立即完成首帧排版。
    private func ensureHeaderHost(
        configuration: ChangesetDocumentConfiguration,
        width: CGFloat
    ) -> SizeObservingHostingView<AnyView>? {
        guard headerHost == nil else {
            return nil
        }

        let wrapped = wrapHostedContent(
            width: width,
            environment: configuration.environment,
            makeContent: configuration.makeHeaderView
        )
        let host = SizeObservingHostingView(rootView: wrapped)
        host.hostedWidth = width
        host.onSizeInvalidated = { [weak self] in
            self?.dirtyHeader = true
            self?.needsLayout = true
        }

        addSubview(host)
        headerHost = host
        dirtyHeader = true
        return host
    }

    /// 按当前有效宽度同步测量头部高度。
    private func measureHeader(width: CGFloat, configuration: ChangesetDocumentConfiguration) {
        guard let headerHost else {
            measuredHeaderHeight = 0
            return
        }

        if abs(headerHost.hostedWidth - width) >= 0.5 {
            updateHeaderHost(headerHost, configuration: configuration, width: width)
        }

        let height = measureHostingView(headerHost)
        measuredHeaderHeight = max(0, height)
    }

    /// 重测所有标脏的已挂载文件行并更新高度记忆表。
    private func measureDirtyRows(
        width: CGFloat,
        configuration: ChangesetDocumentConfiguration
    ) {
        guard !dirtyPaths.isEmpty else {
            return
        }

        let targets = dirtyPaths
        dirtyPaths.removeAll()
        let style = currentSelectionStyle()

        for path in targets {
            guard let host = rowHosts[path], let file = fileByPath[path] else {
                continue
            }

            if abs(host.hostedWidth - width) >= 0.5 {
                let selected = configuration.selection.paths.contains(path)
                updateRowHost(
                    host,
                    file: file,
                    selectionColor: selected ? style.color : nil,
                    emphasized: style.emphasized,
                    configuration: configuration,
                    width: width
                )
            }

            let height = measureHostingView(host)
            let isExpanded = configuration.expandedPaths.contains(path)
            var memory = measuredHeights[path] ?? ChangesetRowHeightMemory()
            memory.record(height: max(1, height), isExpanded: isExpanded)
            measuredHeights[path] = memory
        }
    }

    /// 为指定路径创建独立行托管视图、同步测量真实高度并写入高度记忆表。
    private func mountAndMeasureRow(
        path: String,
        width: CGFloat,
        configuration: ChangesetDocumentConfiguration
    ) -> SizeObservingHostingView<AnyView>? {
        guard rowHosts[path] == nil, let file = fileByPath[path] else {
            return nil
        }

        let host = createRowHost(for: file, width: width, configuration: configuration)
        let height = measureHostingView(host)
        let isExpanded = configuration.expandedPaths.contains(path)

        var memory = measuredHeights[path] ?? ChangesetRowHeightMemory()
        memory.record(height: max(1, height), isExpanded: isExpanded)
        measuredHeights[path] = memory

        return host
    }

    /// 为单个文件创建独立的 `SizeObservingHostingView` 并接入尺寸失效监听。
    private func createRowHost(
        for file: CommitFileChange,
        width: CGFloat,
        configuration: ChangesetDocumentConfiguration
    ) -> SizeObservingHostingView<AnyView> {
        let style = currentSelectionStyle()
        let selected = configuration.selection.paths.contains(file.path)
        let selectionColor = selected ? style.color : nil
        let emphasized = style.emphasized
        let makeRowView = configuration.makeRowView
        let wrapped = wrapHostedContent(
            width: width,
            environment: configuration.environment
        ) {
            makeRowView(file, selectionColor, emphasized)
        }

        let host = SizeObservingHostingView(rootView: wrapped)
        host.hostedWidth = width
        host.minimumHeight = 1
        let path = file.path

        host.onSizeInvalidated = { [weak self] in
            self?.dirtyPaths.insert(path)
            self?.needsLayout = true
        }

        addSubview(host)
        rowHosts[path] = host
        return host
    }

    /// 抑制重复失效通知并读取已绑定列宽后的精确理想高度。
    private func measureHostingView(_ host: SizeObservingHostingView<AnyView>) -> CGFloat {
        host.suppressesInvalidation = true
        defer { host.suppressesInvalidation = false }

        let measured = host.fittingSize
        return measured.height.isFinite ? ceil(measured.height) : 0
    }

    /// 按当前头部与逐文件记忆 / 估计高度计算全部槽位的累计纵向位置。
    private func computeSlotFrames(
        configuration: ChangesetDocumentConfiguration
    ) -> [ChangesetSlotFrame] {
        var frames: [ChangesetSlotFrame] = []
        frames.reserveCapacity(configuration.files.count + 1)

        var cursorY: CGFloat = 0
        frames.append(ChangesetSlotFrame(id: .header, minY: cursorY, height: measuredHeaderHeight))
        cursorY += measuredHeaderHeight

        for file in configuration.files {
            let isExpanded = configuration.expandedPaths.contains(file.path)
            let memory = measuredHeights[file.path]
            let height = memory?.estimatedHeight(
                isExpanded: isExpanded,
                defaultCollapsed: Self.defaultCollapsedRowHeight,
                defaultExpanded: Self.defaultExpandedRowHeight
            ) ?? (isExpanded ? Self.defaultExpandedRowHeight : Self.defaultCollapsedRowHeight)

            frames.append(ChangesetSlotFrame(id: .file(file.path), minY: cursorY, height: height))
            cursorY += height
        }

        return frames
    }

    /// 计算相对重排前锚点的补偿位移。
    private func compensation(
        for anchor: ChangesetScrollAnchor?,
        in newFrames: [ChangesetSlotFrame]
    ) -> CGFloat {
        guard let anchor else {
            return 0
        }

        return ChangesetScrollAnchor.compensationDelta(anchor: anchor, newFrames: newFrames)
    }

    /// 按可达滚动顶边迭代收敛 Zone 1 缺失行挂载，并提交本趟卸载、帧位与滚动修正。
    private func performMountAndCommitPass(
        anchor: ChangesetScrollAnchor?,
        visibleRect: NSRect,
        width: CGFloat,
        configuration: ChangesetDocumentConfiguration,
        newlyMountedHosts: [SizeObservingHostingView<AnyView>]
    ) -> (plannedVisibleTop: CGFloat, plan: ChangesetMountPlan) {
        var hosts = newlyMountedHosts
        var frames: [ChangesetSlotFrame] = []
        var deltaY: CGFloat = 0
        var plannedVisibleTop: CGFloat = 0
        var plan = ChangesetMountPlan(
            syncMountPaths: [],
            preloadMountPaths: [],
            unmountPaths: [],
            visibleExpandedPaths: [],
            overscanExpandedPaths: []
        )

        // 同步挂载 Zone 1 全部缺失行并最多迭代 4 轮收敛其真实高度，确保首帧与滚动期间零白块。
        for iteration in 0 ... 4 {
            frames = computeSlotFrames(configuration: configuration)
            deltaY = compensation(for: anchor, in: frames)
            plannedVisibleTop = ChangesetScrollAnchor.clampedVisibleTop(
                visibleRect.minY + deltaY,
                frames: frames,
                visibleHeight: visibleRect.height
            )
            plan = makeMountPlan(
                frames: frames,
                visibleTop: plannedVisibleTop,
                visibleHeight: visibleRect.height,
                configuration: configuration
            )

            guard iteration < 4, !plan.syncMountPaths.isEmpty else {
                break
            }

            for path in plan.syncMountPaths {
                if let host = mountAndMeasureRow(path: path, width: width, configuration: configuration) {
                    hosts.append(host)
                }
            }
        }

        for path in plan.unmountPaths {
            unmountRow(path)
        }

        applySlotFrames(frames, width: width, newlyMountedHosts: hosts)
        finalizeDocumentSizeAndScroll(
            frames: frames,
            width: width,
            visibleRect: visibleRect,
            deltaY: deltaY
        )

        return (plannedVisibleTop, plan)
    }

    /// 依据当前有效视口与第一响应者锁定集合生成三区挂载与卸载计划。
    private func makeMountPlan(
        frames: [ChangesetSlotFrame],
        visibleTop: CGFloat,
        visibleHeight: CGFloat,
        configuration: ChangesetDocumentConfiguration
    ) -> ChangesetMountPlan {
        let zones = ChangesetViewportZones(visibleTop: visibleTop, visibleHeight: visibleHeight)

        return zones.plan(
            frames: frames,
            expandedPaths: configuration.expandedPaths,
            mountedPaths: Set(rowHosts.keys),
            lockedPaths: lockedResponderPaths()
        )
    }

    /// 更新头部与全部已挂载行宿主的 `frame`，并对本轮新建宿主执行首帧子树排版。
    private func applySlotFrames(
        _ frames: [ChangesetSlotFrame],
        width: CGFloat,
        newlyMountedHosts: [SizeObservingHostingView<AnyView>]
    ) {
        if let headerHost {
            let target = NSRect(x: 0, y: 0, width: width, height: measuredHeaderHeight)

            if headerHost.frame != target {
                headerHost.frame = target
            }
        }

        for slot in frames {
            guard let path = slot.filePath, let host = rowHosts[path] else {
                continue
            }

            let target = NSRect(x: 0, y: slot.minY, width: width, height: slot.height)

            if host.frame != target {
                host.frame = target
            }
        }

        for host in newlyMountedHosts {
            host.suppressesInvalidation = true
            host.layoutSubtreeIfNeeded()
            host.suppressesInvalidation = false
        }
    }

    /// 更新文档总高度并在同一布局帧内原子补偿 `NSClipView` 滚动原点。
    private func finalizeDocumentSizeAndScroll(
        frames: [ChangesetSlotFrame],
        width: CGFloat,
        visibleRect: NSRect,
        deltaY: CGFloat
    ) {
        slotFrames = frames
        hasCompletedInitialLayout = true

        let totalHeight = frames.last?.maxY ?? measuredHeaderHeight
        let documentHeight = max(totalHeight, visibleRect.height)
        let shrankDocument = documentHeight < frame.height - 0.5
        let originBeforeResize = enclosingScrollView?.contentView.bounds.origin

        isAdjustingScrollOrigin = true
        defer { isAdjustingScrollOrigin = false }

        if abs(frame.width - width) >= 0.5 || abs(frame.height - documentHeight) >= 0.5 {
            setFrameSize(NSSize(width: width, height: documentHeight))
        }

        guard let scrollView = enclosingScrollView else {
            return
        }

        let clipView = scrollView.contentView
        var targetBounds = clipView.bounds
        targetBounds.origin.y = visibleRect.minY + deltaY
        let constrained = clipView.constrainBoundsRect(targetBounds).origin

        let needsCompensation = abs(deltaY) >= ChangesetScrollAnchor.compensationThreshold

        if
            !needsCompensation,
            let originBeforeResize,
            originBeforeResize.y < constrained.y - ChangesetScrollAnchor.compensationThreshold
        {
            // 顶部弹性越界期间不因下方槽位高度变化（含 `setFrameSize` 触发的默认夹紧）被打断归零。
            if abs(clipView.bounds.origin.y - originBeforeResize.y) >= ChangesetScrollAnchor.compensationThreshold {
                clipView.scroll(to: originBeforeResize)
                scrollView.reflectScrolledClipView(clipView)
            }

            return
        }

        let needsShrinkClamp = shrankDocument
            && clipView.bounds.origin.y > constrained.y + ChangesetScrollAnchor.compensationThreshold

        if needsCompensation || needsShrinkClamp {
            clipView.scroll(to: constrained)
            scrollView.reflectScrolledClipView(clipView)
        }
    }

    /// 更新 Zone 2 预载队列并在队列非空时安排异步分批挂载。
    private func updatePreloadQueue(_ paths: [String]) {
        pendingPreloadPaths = paths

        guard !paths.isEmpty, !preloadScheduled else {
            return
        }

        preloadScheduled = true

        DispatchQueue.main.async { [weak self] in
            self?.runPreloadBatch()
        }
    }

    /// 按单批 4 ms 预算分批挂载 Zone 2 近邻行，尊重展开行软上限避免与 Zone 3 抖动。
    private func runPreloadBatch() {
        preloadScheduled = false

        guard !needsLayout, let configuration, lastLaidOutWidth > 0, !pendingPreloadPaths.isEmpty else {
            return
        }

        let width = lastLaidOutWidth
        let deadline = ContinuousClock.now + Self.preloadBatchBudget
        var mountedExpandedCount = rowHosts.keys.filter { configuration.expandedPaths.contains($0) }.count
        var didMountAny = false

        while !pendingPreloadPaths.isEmpty {
            let path = pendingPreloadPaths.removeFirst()

            guard rowHosts[path] == nil, let file = fileByPath[path] else {
                continue
            }

            let isExpanded = configuration.expandedPaths.contains(path)

            if isExpanded, mountedExpandedCount >= ChangesetViewportZones.maxMountedExpandedRows {
                continue
            }

            let host = createRowHost(for: file, width: width, configuration: configuration)
            let height = measureHostingView(host)

            pendingPreloadHeights[path] = (max(1, height), isExpanded)
            didMountAny = true

            if isExpanded {
                mountedExpandedCount += 1
            }

            guard ContinuousClock.now < deadline else {
                break
            }
        }

        if didMountAny {
            needsLayout = true
        }

        if !pendingPreloadPaths.isEmpty {
            preloadScheduled = true

            DispatchQueue.main.async { [weak self] in
                self?.runPreloadBatch()
            }
        }
    }

    /// 仅在可见或预载展开列表实际变化时向上层调度器上报优先级。
    private func reportPriorities(
        visible: [String],
        overscan: [String],
        callback: (([String], [String]) -> Void)?
    ) {
        guard let callback else {
            return
        }

        guard visible != lastReportedVisible || overscan != lastReportedOverscan else {
            return
        }

        lastReportedVisible = visible
        lastReportedOverscan = overscan
        callback(visible, overscan)
    }
}
