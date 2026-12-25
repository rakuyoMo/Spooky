import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessPullRequestConversationEngine

/// Pull Request 讨论、参与者与纯算法规则引擎：薄桥接至 Rust ``FfiPullRequestConversationEngine`` 及 ``ffiPr*``。
@MainActor
public final class HeadlessPullRequestConversationEngine {
    /// 底层 Rust 讨论状态机。
    package let ffi: FfiPullRequestConversationEngine

    /// 当前只读快照。
    public var snapshot: HeadlessPullRequestConversationSnapshot {
        HeadlessPullRequestConversationSnapshot(ffi: ffi.snapshot())
    }

    /// 创建独立的讨论状态机。
    public init() {
        ffi = FfiPullRequestConversationEngine()
    }

    /// 使用既有 Rust 讨论状态机构造无头封装。
    package init(ffi: FfiPullRequestConversationEngine) {
        self.ffi = ffi
    }

    /// 读取指定请求的讨论选中行键列表。
    public func selection(for id: PullRequestID) -> [HeadlessConversationItemKey] {
        ffi.selection(id: id.ffi).map(HeadlessConversationItemKey.init(ffi:))
    }

    /// 保存指定请求的讨论选中行键列表。
    public func setSelection(_ keys: [HeadlessConversationItemKey], for id: PullRequestID) {
        ffi.setSelection(id: id.ffi, keys: keys.map(\.ffiValue))
    }

    /// 读取指定请求的折叠提交组（日历日零点整秒数集合）。
    public func collapsedGroups(for id: PullRequestID) -> Set<Int64> {
        Set(ffi.collapsedGroups(id: id.ffi))
    }

    /// 覆盖设置指定请求的折叠提交组集合。
    public func setCollapsedGroups(_ days: Set<Int64>, for id: PullRequestID) {
        ffi.setCollapsedGroups(id: id.ffi, days: Array(days))
    }

    /// 切换指定请求某个提交组的折叠状态，返回切换后是否折叠。
    @discardableResult
    public func toggleCollapsedGroup(_ dayEpochSecs: Int64, for id: PullRequestID) -> Bool {
        ffi.toggleCollapsedGroup(id: id.ffi, dayEpochSecs: dayEpochSecs)
    }

    /// 异步读取比较范围 `base..target` 的全部提交与参与者。
    public func executeLoad(base: String, target: String, runner: GitRunner) async {
        do {
            try await runner.remote?.requireBundledWrapper()
        } catch {
            return
        }

        let ffiEngine = ffi
        let ffiRunner = runner.ffi

        try? await withRustCancellation { token in
            await ffiEngine.executeLoad(
                base: base,
                target: target,
                runner: ffiRunner,
                cancelToken: token
            )
        }
    }

    /// 注册状态变更监听，返回释放时自动注销的订阅句柄。
    public func subscribeChanges(
        _ handler: @escaping @MainActor @Sendable (UInt64) -> Void
    ) -> HeadlessPullRequestSubscription {
        let ffiEngine = ffi
        let id = ffiEngine.subscribeChanges(listener: PullRequestChangeListenerBridge(handler: handler))
        return HeadlessPullRequestSubscription { ffiEngine.unsubscribeChanges(id: id) }
    }

    /// 清空已加载提交与参与者（保留讨论选区与提交组折叠记忆）。
    public func close() {
        ffi.close()
    }
}

// MARK: - Pure Conversation & Review Helpers

extension HeadlessPullRequestConversationEngine {
    /// 聚合评论、时间线事件、评审线程与按日提交组为统一升序时间线（紧凑二进制下标协议，零大对象跨 FFI 拷贝）。
    public nonisolated static func buildTimeline(
        comments: [PullRequestComment],
        events: [PullRequestEvent],
        reviewThreads: [PullRequestReviewThread],
        commits: [HistoryCommit],
        dayStarts: [Date]
    ) -> [HeadlessPullRequestTimelineEntry] {
        let input = ConversationPackedCodec.encodeTimeline(
            comments: comments,
            events: events,
            reviewThreads: reviewThreads,
            commits: commits,
            dayStarts: dayStarts
        )
        let output = ffiPrBuildTimelinePacked(input: input)

        return ConversationPackedCodec.decodeTimeline(
            output,
            comments: comments,
            events: events,
            reviewThreads: reviewThreads,
            commits: commits
        )
    }

    /// 按各提交对应的日历日零点将提交分组成按日提交组。
    public nonisolated static func groupCommitsByDay(
        _ commits: [HistoryCommit],
        dayStarts: [Date]
    ) -> [HeadlessPullRequestCommitGroup] {
        ffiPrGroupCommitsByDay(
            commits: commits.map(EngineFFI.toFFI),
            dayStartsEpochSecs: dayStarts.map(\.timeIntervalSince1970)
        )
        .map(HeadlessPullRequestCommitGroup.init(ffi:))
    }

    /// 按固定时区偏移秒数将提交分组成按日提交组。
    public nonisolated static func groupCommitsByDay(
        _ commits: [HistoryCommit],
        tzOffsetSeconds: Int
    ) -> [HeadlessPullRequestCommitGroup] {
        ffiPrGroupCommitsByDayWithTzOffset(
            commits: commits.map(EngineFFI.toFFI),
            tzOffsetSecs: Int64(tzOffsetSeconds)
        )
        .map(HeadlessPullRequestCommitGroup.init(ffi:))
    }

    /// 合并相邻同操作者的标签增删等时间线事件（紧凑二进制下标协议）。
    public nonisolated static func groupTimelineEvents(
        _ events: [PullRequestEvent]
    ) -> [HeadlessPullRequestTimelineEventGroup] {
        let input = ConversationPackedCodec.encodeEvents(events)
        let output = ffiPrGroupTimelineEventsPacked(input: input)

        return ConversationPackedCodec.decodeEventGroups(output, events: events)
    }

    /// 筛选归属指定变更文件（匹配当前路径或重命名前路径）的代码评审线程（紧凑二进制下标协议）。
    public nonisolated static func matchingThreads(
        forPath path: String,
        originalPath: String?,
        in reviewThreads: [PullRequestReviewThread]
    ) -> [PullRequestReviewThread] {
        guard !reviewThreads.isEmpty else {
            return []
        }

        let input = ConversationPackedCodec.encodeMatchingThreads(
            path: path,
            originalPath: originalPath,
            reviewThreads: reviewThreads
        )
        let indices = ffiPrMatchingThreadIndicesPacked(input: input)

        return indices.compactMap { rawIndex in
            let index = Int(rawIndex)
            return reviewThreads.indices.contains(index) ? reviewThreads[index] : nil
        }
    }

    /// 将文件的评审线程按行号锚定至对应补丁块或文件头区域（紧凑二进制零字符串下标协议）。
    public nonisolated static func anchorThreadsToHunks(
        hunks: [HeadlessDiffHunkAnchorInput],
        threads: [PullRequestReviewThread],
        isUnified: Bool
    ) -> HeadlessAnchoredReviewThreads {
        let input = ConversationPackedCodec.encodeAnchorThreads(
            hunks: hunks,
            linesOf: \.lines,
            oldNumberOf: \.oldNumber,
            newNumberOf: \.newNumber,
            threads: threads,
            isUnified: isUnified
        )
        let output = ffiPrAnchorThreadIndicesPacked(input: input)

        return ConversationPackedCodec.decodeAnchoredThreads(
            output,
            hunkIDs: hunks.map(\.hunkID),
            threads: threads
        )
    }

    /// 直接对 ``DiffHunk`` 列表执行评审线程锚定，避免中间行号数组分配。
    public nonisolated static func anchorThreadsToHunks(
        hunks: [DiffHunk],
        threads: [PullRequestReviewThread],
        isUnified: Bool
    ) -> HeadlessAnchoredReviewThreads {
        let input = ConversationPackedCodec.encodeAnchorThreads(
            hunks: hunks,
            linesOf: \.lines,
            oldNumberOf: \.oldNumber,
            newNumberOf: \.newNumber,
            threads: threads,
            isUnified: isUnified
        )
        let output = ffiPrAnchorThreadIndicesPacked(input: input)

        return ConversationPackedCodec.decodeAnchoredThreads(
            output,
            hunkIDs: hunks.map(\.id),
            threads: threads
        )
    }

    /// 统计变更集各文件（按当前路径）上的评审评论总数（紧凑二进制 O(T + F) 索引协议）。
    public nonisolated static func fileReviewCommentCounts(
        files: [HeadlessReviewFileRef],
        reviewThreads: [PullRequestReviewThread]
    ) -> [String: Int] {
        guard !files.isEmpty, !reviewThreads.isEmpty else {
            return [:]
        }

        let input = ConversationPackedCodec.encodeFileReviewCommentCounts(
            files: files,
            path: \.path,
            originalPath: \.originalPath,
            reviewThreads: reviewThreads
        )
        let counts = ffiPrFileReviewCommentCountsPacked(input: input)

        var result: [String: Int] = [:]

        for index in files.indices where index < counts.count && counts[index] > 0 {
            result[files[index].path] = Int(counts[index])
        }

        return result
    }

    /// 直接对 ``CommitFileChange`` 列表统计评审评论总数，避免中间文件引用数组分配。
    public nonisolated static func fileReviewCommentCounts(
        files: [CommitFileChange],
        reviewThreads: [PullRequestReviewThread]
    ) -> [String: Int] {
        guard !files.isEmpty, !reviewThreads.isEmpty else {
            return [:]
        }

        let input = ConversationPackedCodec.encodeFileReviewCommentCounts(
            files: files,
            path: \.path,
            originalPath: \.originalPath,
            reviewThreads: reviewThreads
        )
        let counts = ffiPrFileReviewCommentCountsPacked(input: input)

        var result: [String: Int] = [:]

        for index in files.indices where index < counts.count && counts[index] > 0 {
            result[files[index].path] = Int(counts[index])
        }

        return result
    }

    /// 解析代码评审位置携带的 `diffHunk` 为带新旧行号与目标高亮标记的片段行列表。
    public nonisolated static func parseDiffSnippet(
        location: PullRequestCodeLocation
    ) -> [HeadlessDiffSnippetRow] {
        ffiPrParseDiffSnippet(location: location.ffi)
            .map(HeadlessDiffSnippetRow.init(ffi:))
    }

    /// 在给定 UTF-16 光标位置检测是否存在 `@` 提及补全触发。
    public nonisolated static func detectMention(
        in text: String,
        utf16Caret: Int
    ) -> HeadlessMentionTrigger? {
        ffiPrDetectMention(
            text: text,
            utf16Caret: UInt64(max(0, utf16Caret))
        )
        .map(HeadlessMentionTrigger.init(ffi:))
    }

    /// 汇总请求作者、指派人、评论参与人与项目成员为去重后的 `@` 提及候选列表。
    public nonisolated static func mentionCandidates(
        request: PullRequest,
        comments: [PullRequestComment],
        members: [HostingUser]
    ) -> [HostingUser] {
        ffiPrMentionCandidates(
            request: request.ffi,
            comments: comments.map(\.ffi),
            members: members.map(\.ffi)
        )
        .map(HostingUser.init(ffi:))
    }

    /// 按查询词过滤并排序 `@` 提及候选用户。
    public nonisolated static func matchMentions(
        query: String,
        candidates: [HostingUser]
    ) -> [HostingUser] {
        ffiPrMatchMentions(
            query: query,
            candidates: candidates.map(\.ffi)
        )
        .map(HostingUser.init(ffi:))
    }
}

// MARK: - Pull Request Permission & Status Rules

extension HeadlessPullRequestConversationEngine {
    /// 判断当前是否允许检出指定 Pull Request。
    public nonisolated static func canCheckOutPullRequest(
        request: PullRequest,
        canWrite: Bool,
        selectedRemote: String?,
        branches: [RepositoryReference],
        divergence: [String: ReferenceDivergence],
        headBranch: String?
    ) -> Bool {
        ffiPrCanCheckOutPullRequest(
            request: request.ffi,
            canWrite: canWrite,
            selectedRemote: selectedRemote,
            branches: branches.map(EngineFFI.toFFI),
            divergence: divergence.mapValues(EngineFFI.toFFI),
            headBranch: headBranch
        )
    }

    /// 判断是否允许增删请求的标签。
    public nonisolated static func canEditLabels(hasAccount: Bool) -> Bool {
        ffiPrCanEditLabels(hasAccount: hasAccount)
    }

    /// 判断当前用户是否可编辑整个 Pull Request。
    public nonisolated static func canEditPullRequest(
        _ request: PullRequest,
        currentUser: String?
    ) -> Bool {
        ffiPrCanEditPullRequest(request: request.ffi, currentUser: currentUser)
    }

    /// 判断当前用户是否可编辑 Pull Request 标题。
    public nonisolated static func canEditTitle(
        _ request: PullRequest,
        currentUser: String?
    ) -> Bool {
        ffiPrCanEditTitle(request: request.ffi, currentUser: currentUser)
    }

    /// 判断当前用户是否可编辑 Pull Request 描述。
    public nonisolated static func canEditDescription(
        _ request: PullRequest,
        currentUser: String?
    ) -> Bool {
        ffiPrCanEditDescription(request: request.ffi, currentUser: currentUser)
    }

    /// 判断当前用户是否可编辑或删除指定评论。
    public nonisolated static func canModifyComment(
        _ comment: PullRequestComment,
        currentUser: String?
    ) -> Bool {
        ffiPrCanModifyComment(comment: comment.ffi, currentUser: currentUser)
    }

    /// 判断是否允许回复指定评论。
    public nonisolated static func canReply(
        to comment: PullRequestComment,
        service: HostingService?,
        hasAccount: Bool
    ) -> Bool {
        ffiPrCanReply(
            comment: comment.ffi,
            service: service?.ffi,
            hasAccount: hasAccount
        )
    }

    /// 结合本地缓存与请求自身字段解析有效的合并冲突状态。
    public nonisolated static func effectiveConflictStatus(
        request: PullRequest,
        conflictStatuses: [PullRequestID: PullRequestConflictStatus]
    ) -> PullRequestConflictStatus {
        let entries = conflictStatuses.map { id, status in
            FfiPullRequestConflictEntry(id: id.ffi, status: status.ffi)
        }

        return PullRequestConflictStatus(
            ffi: ffiPrEffectiveConflictStatus(
                request: request.ffi,
                conflictStatuses: entries
            )
        )
    }
}
