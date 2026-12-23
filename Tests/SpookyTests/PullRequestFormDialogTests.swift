import Foundation
import SpookyDomain
import Testing

@testable import Spooky

// MARK: - PullRequestFormDialogTests

/// 新建与修改请求表单的自动提交信息、查重拦截与冲突预览纯规则。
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

    /// 核对新建与编辑模式下查重状态及基础字段对提交可用性的影响。
    @Test("新建查重提交拦截与编辑模式豁免")
    func duplicateCheckCanSubmitRules() {
        let existing = Self.pullRequest(number: 42, title: "Existing PR")

        // 新建模式下查重中与已命中重复时禁止提交，其余状态允许提交
        let newCases: [(DuplicatePullRequestState, Bool)] = [
            (.found(existing), false),
            (.checking, false),
            (.absent, true),
            (.failed, true),
            (.idle, true),
        ]

        for (state, expected) in newCases {
            #expect(
                PullRequestFormDialog.canSubmitForm(
                    hasBranches: true,
                    title: "Feature",
                    isIdentical: false,
                    canWrite: true,
                    duplicateState: state,
                    isEditing: false
                ) == expected
            )
        }

        // 缺少分支或空白标题时始终禁止提交
        #expect(
            !PullRequestFormDialog.canSubmitForm(
                hasBranches: false,
                title: "Feature",
                isIdentical: false,
                canWrite: true,
                duplicateState: .absent,
                isEditing: false
            )
        )
        #expect(
            !PullRequestFormDialog.canSubmitForm(
                hasBranches: true,
                title: "   ",
                isIdentical: false,
                canWrite: true,
                duplicateState: .absent,
                isEditing: false
            )
        )

        // 编辑模式不受查重状态阻塞
        for state: DuplicatePullRequestState in [.found(existing), .checking] {
            #expect(
                PullRequestFormDialog.canSubmitForm(
                    hasBranches: true,
                    title: "Feature",
                    isIdentical: false,
                    canWrite: true,
                    duplicateState: state,
                    isEditing: true
                )
            )
        }
    }

    /// 核对重复请求提示文案仅在 `.found` 时返回编号与标题。
    @Test("重复请求错误提示文案规则")
    func duplicateCheckErrorMessageRules() {
        let existing = Self.pullRequest(number: 42, title: "Existing PR")

        let message = PullRequestFormDialog.duplicateErrorMessage(state: .found(existing)) { key, arguments in
            let argsText = arguments.map { "\($0)" }.joined(separator: " | ")
            return "\(key): \(argsText)"
        }

        #expect(message == "duplicate.exists: #42 | Existing PR")

        for state: DuplicatePullRequestState in [.idle, .checking, .absent, .failed] {
            let empty = PullRequestFormDialog.duplicateErrorMessage(state: state) { key, _ in key }
            #expect(empty == nil)
        }
    }

    /// 核对合并冲突预览状态映射、文件数量摘要格式，以及冲突不阻断创建表单提交。
    @Test("合并冲突预览映射与文件摘要规则")
    func conflictPreviewAndSummaryRules() {
        #expect(PullRequestFormDialog.conflictPreviewState(from: .clean) == .clean)
        #expect(PullRequestFormDialog.conflictPreviewState(from: .unchanged) == .unchanged)
        #expect(
            PullRequestFormDialog.conflictPreviewState(from: .conflicts(["Sources/A.swift", "Sources/B.swift"]))
                == .conflicts(["Sources/A.swift", "Sources/B.swift"])
        )
        #expect(
            PullRequestFormDialog.conflictPreviewState(from: .unavailable("unreadable"))
                == .unavailable
        )

        // 1 个、3 个与超过 3 个冲突文件时的摘要格式
        #expect(PullRequestFormDialog.conflictFilesSummary(["Sources/A.swift"]) == "Sources/A.swift")
        #expect(
            PullRequestFormDialog.conflictFilesSummary(["a.swift", "b.swift", "c.swift"])
                == "a.swift, b.swift, c.swift"
        )

        let more = PullRequestFormDialog.conflictFilesSummary(["a.swift", "b.swift", "c.swift", "d.swift", "e.swift"])
        let expectedMore = AppLocalization.text("pullRequests.form.conflicts.more", "a.swift, b.swift, c.swift", 2)
        #expect(more == expectedMore)

        // 检测到冲突时仍允许创建提交
        #expect(
            PullRequestFormDialog.canSubmitForm(
                hasBranches: true,
                title: "Fix",
                isIdentical: false,
                canWrite: true,
                duplicateState: .absent,
                isEditing: false
            )
        )
    }
}

// MARK: - Helpers

extension PullRequestFormDialogTests {
    /// 构造具有指定提交信息的提交记录。
    private static func commit(message: String) -> HistoryCommit {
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

    /// 构造最小化请求记录。
    private static func pullRequest(number: Int, title: String) -> PullRequest {
        PullRequest(
            id: PullRequestID(instance: .github, project: "owner/repo", number: number),
            title: title,
            body: "",
            state: .open,
            isDraft: false,
            author: HostingUser(username: "me", name: nil),
            createdAt: .distantPast,
            updatedAt: .distantPast,
            source: PullRequestBranch(project: "owner/repo", branch: "feature", sha: "aaa"),
            target: PullRequestBranch(project: "owner/repo", branch: "main", sha: "bbb")
        )
    }
}
