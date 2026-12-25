import Foundation
import SpookyDomain
import SpookyMacAdapters
import SpookyServices

// MARK: - MentionCompletion

/// 评论里 `@` 的补全：委托 Rust ``HeadlessPullRequestConversationEngine`` 纯函数识别提及触发与筛选候选。
enum MentionCompletion {
    /// 光标处正在输入的提及。
    struct Trigger: Equatable {
        /// `@` 之后、光标之前的查询。
        let query: String

        /// 选中候选后被替换的文字范围，从 `@` 到光标，以 UTF-16 计。
        let range: NSRange
    }

    /// 查找光标处的提及：委托 Rust 识别词首或非标识符字符后的 `@`（排除邮箱地址）。
    ///
    /// - Parameters:
    ///   - text: 评论的全文。
    ///   - caret: 光标的 UTF-16 位置。
    static func detect(in text: String, caret: Int) -> Trigger? {
        guard (0 ... text.utf16.count).contains(caret) else {
            return nil
        }

        guard let trigger = HeadlessPullRequestConversationEngine.detectMention(in: text, utf16Caret: caret) else {
            return nil
        }

        return Trigger(
            query: trigger.query,
            range: NSRange(location: trigger.utf16Location, length: trigger.utf16Length)
        )
    }

    /// 能提及的用户：委托 Rust 按作者 → 评论作者 → 指派人 → 项目成员去重并排除空用户名与 `[bot]`。
    static func candidates(
        for request: PullRequest,
        comments: [PullRequestComment],
        members: [HostingUser]
    ) -> [HostingUser] {
        HeadlessPullRequestConversationEngine.mentionCandidates(
            request: request,
            comments: comments,
            members: members
        )
    }

    /// 按查询筛选用户并生成插入 `@用户名 ` 的补全项。
    static func matches(_ query: String, in users: [HostingUser]) -> [CommitCompletion] {
        HeadlessPullRequestConversationEngine.matchMentions(query: query, candidates: users)
            .map { CommitCompletion(id: "@" + $0.username, content: .user($0), insertion: "@" + $0.username + " ") }
    }
}
