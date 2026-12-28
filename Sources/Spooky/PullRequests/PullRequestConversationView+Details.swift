import Foundation
import SpookyDomain

// MARK: - Details Expansion State

extension PullRequestConversationView.Coordinator {
    /// 标识讨论列表中某一行的某一处 `<details>` 折叠块。
    struct DetailsKey: Hashable {
        /// 所属讨论行身份键。
        let itemKey: PullRequestConversationItem.Key

        /// 折叠块在对应行 Markdown AST 中的确定性路径（多区域行含命名空间前缀）。
        let path: String
    }

    /// 供同 PR 刷新增量清理复用的新旧快照与索引上下文。
    private struct PruneContext {
        /// 刷新前的会话快照。
        let oldSnapshot: PullRequestConversationView.Snapshot

        /// 刷新后的会话快照。
        let newSnapshot: PullRequestConversationView.Snapshot

        /// 旧评论按编号索引。
        let oldComments: [Int: PullRequestComment]

        /// 新评论按编号索引。
        let newComments: [Int: PullRequestComment]

        /// 旧时间线事件组按编号索引。
        let oldEventGroups: [String: PullRequestTimelineEventGroup]

        /// 新时间线事件组按编号索引。
        let newEventGroups: [String: PullRequestTimelineEventGroup]

        /// 旧代码评审线程按编号索引。
        let oldThreads: [String: PullRequestReviewThread]

        /// 新代码评审线程按编号索引。
        let newThreads: [String: PullRequestReviewThread]
    }

    /// 构造供指定讨论行展示单元格与离屏测高宿主共用的 `<details>` 状态接管回调。
    func detailsExpansion(for key: PullRequestConversationItem.Key) -> PullRequestMarkdownView.DetailsExpansion {
        PullRequestMarkdownView.DetailsExpansion(
            isExpanded: { [weak self] path, defaultOpen in
                guard let self else {
                    return defaultOpen
                }

                return expandedDetails[DetailsKey(itemKey: key, path: path)] ?? defaultOpen
            },
            toggle: { [weak self] path, defaultOpen in
                self?.toggleDetails(for: key, path: path, defaultOpen: defaultOpen)
            }
        )
    }

    /// 切换指定行与路径的 `<details>` 展开状态，并在恢复默认态时回收字典条目，同步刷新行与行高。
    func toggleDetails(
        for key: PullRequestConversationItem.Key,
        path: String,
        defaultOpen: Bool
    ) {
        let detailsKey = DetailsKey(itemKey: key, path: path)
        let current = expandedDetails[detailsKey] ?? defaultOpen
        let next = !current

        // 切回文档默认展开态时移除覆盖记录，避免无效状态长期残留
        if next == defaultOpen {
            expandedDetails.removeValue(forKey: detailsKey)
        } else {
            expandedDetails[detailsKey] = next
        }

        // 清理高度缓存并同步刷新该行单元格与行高
        reloadRowAndHeight(for: key)
    }

    /// 同一 PR 数据刷新时，仅移除已删除条目或正文已变更条目上的 `<details>` 展开态，保留其余未变动条目。
    func pruneExpandedDetails(
        from oldSnapshot: PullRequestConversationView.Snapshot,
        to newSnapshot: PullRequestConversationView.Snapshot
    ) {
        guard !expandedDetails.isEmpty else {
            return
        }

        // 1. 单遍扫描已展开键涉及的行类型，按需惰性构建对应新旧索引字典并防止重复键崩溃
        var hasCommentEntries = false
        var hasEventEntries = false
        var hasThreadEntries = false

        for key in expandedDetails.keys {
            switch key.itemKey {
            case .comment:
                hasCommentEntries = true

            case .event:
                hasEventEntries = true

            case .reviewThread:
                hasThreadEntries = true

            default:
                break
            }
        }

        let context = PruneContext(
            oldSnapshot: oldSnapshot,
            newSnapshot: newSnapshot,
            oldComments: hasCommentEntries
                ? Dictionary(oldSnapshot.comments.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
                : [:],
            newComments: hasCommentEntries
                ? Dictionary(newSnapshot.comments.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
                : [:],
            oldEventGroups: hasEventEntries
                ? Dictionary(
                    PullRequestTimelineEventGroup.group(oldSnapshot.events).map { ($0.id, $0) },
                    uniquingKeysWith: { first, _ in first }
                )
                : [:],
            newEventGroups: hasEventEntries
                ? Dictionary(
                    PullRequestTimelineEventGroup.group(newSnapshot.events).map { ($0.id, $0) },
                    uniquingKeysWith: { first, _ in first }
                )
                : [:],
            oldThreads: hasThreadEntries
                ? Dictionary(oldSnapshot.reviewThreads.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
                : [:],
            newThreads: hasThreadEntries
                ? Dictionary(newSnapshot.reviewThreads.map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
                : [:]
        )

        // 2. 逐条核对已记录键是否仍对应未变更的正文，失效则移除
        let staleKeys = expandedDetails.keys.filter { isDetailsKeyStale($0, in: context) }

        for key in staleKeys {
            expandedDetails.removeValue(forKey: key)
        }
    }
}

// MARK: - Private

extension PullRequestConversationView.Coordinator {
    /// 从形如 `"c42/b.0"` 的评审线程命名空间路径中解析评论编号 `42`。
    private static func reviewCommentID(fromScopedPath path: String) -> Int? {
        guard path.hasPrefix("c"), let slash = path.firstIndex(of: "/") else {
            return nil
        }

        let idStart = path.index(after: path.startIndex)
        return Int(path[idStart ..< slash])
    }

    /// 判定单条 `<details>` 展开记录在同 PR 刷新后是否因条目删除或正文编辑而失效。
    private func isDetailsKeyStale(_ detailsKey: DetailsKey, in context: PruneContext) -> Bool {
        switch detailsKey.itemKey {
        case .description:
            return context.oldSnapshot.request.body != context.newSnapshot.request.body

        case .comment(let commentID):
            guard let newComment = context.newComments[commentID] else {
                return true
            }

            return context.oldComments[commentID]?.body != newComment.body

        case .event(let groupID):
            guard let newGroup = context.newEventGroups[groupID] else {
                return true
            }

            return context.oldEventGroups[groupID] != newGroup

        case .reviewThread(let threadID):
            return isReviewThreadDetailsStale(
                path: detailsKey.path,
                oldThread: context.oldThreads[threadID],
                newThread: context.newThreads[threadID]
            )

        default:
            return false
        }
    }

    /// 判定代码评审线程内某条评论对应的 `<details>` 记录是否已因线程删除、评论删除或评论编辑而失效。
    private func isReviewThreadDetailsStale(
        path: String,
        oldThread: PullRequestReviewThread?,
        newThread: PullRequestReviewThread?
    ) -> Bool {
        guard let newThread else {
            return true
        }

        guard let commentID = Self.reviewCommentID(fromScopedPath: path) else {
            return oldThread != newThread
        }

        guard let newComment = newThread.comments.first(where: { $0.id == commentID }) else {
            return true
        }

        let oldComment = oldThread?.comments.first(where: { $0.id == commentID })
        return oldComment?.body != newComment.body
    }
}
