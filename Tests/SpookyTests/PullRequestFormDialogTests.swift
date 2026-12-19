import Foundation
import SpookyDomain
import Testing

@testable import Spooky

// MARK: - PullRequestFormDialogTests

/// 新建请求的自动提交信息规则。
struct PullRequestFormDialogTests {
    /// 单提交预填标题与多行正文，保留手动编辑字段；多提交不产生自动值。
    @Test("新建请求只用唯一差集提交预填未编辑字段")
    func commitMessagePrefill() throws {
        let commit = Self.commit(message: "Add feature\n\nFirst paragraph.\nSecond paragraph.")

        let prefill = try #require(
            PullRequestFormDialog.commitMessagePrefill(
                commits: [commit],
                preservesTitle: false,
                preservesBody: false
            )
        )

        #expect(prefill.title == "Add feature")
        #expect(prefill.body == "First paragraph.\nSecond paragraph.")

        let edited = try #require(
            PullRequestFormDialog.commitMessagePrefill(
                commits: [commit],
                preservesTitle: true,
                preservesBody: false
            )
        )

        #expect(edited.title == nil)
        #expect(edited.body == "First paragraph.\nSecond paragraph.")

        let editedBody = try #require(
            PullRequestFormDialog.commitMessagePrefill(
                commits: [commit],
                preservesTitle: false,
                preservesBody: true
            )
        )

        #expect(editedBody.title == "Add feature")
        #expect(editedBody.body == nil)
        #expect(
            PullRequestFormDialog.commitMessagePrefill(
                commits: [commit, Self.commit(message: "Second")],
                preservesTitle: false,
                preservesBody: false
            ) == nil
        )
        #expect(
            PullRequestFormDialog.commitMessagePrefill(
                commits: [commit],
                preservesTitle: false,
                preservesBody: false,
                comparisonIsCurrent: false
            ) == nil
        )
    }

}

extension PullRequestFormDialogTests {
    /// 构造具有指定提交信息的提交记录。
    fileprivate static func commit(message: String) -> HistoryCommit {
        HistoryCommit(
            id: String(repeating: "a", count: 40),
            tree: String(repeating: "b", count: 40),
            parents: [],
            author: "author",
            authorEmail: "author@example.com",
            authorDate: .distantPast,
            committer: "committer",
            committerEmail: "committer@example.com",
            commitDate: .distantPast,
            message: message
        )
    }
}
