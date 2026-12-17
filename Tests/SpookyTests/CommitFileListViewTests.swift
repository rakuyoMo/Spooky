import AppKit
import Foundation
import SpookyDomain
import SwiftUI
import Testing

@testable import Spooky

// MARK: - CommitFileListViewTests

/// 验证整页提交左栏的提交卡片按内容增长，并在超长正文时保持滚动上限。
@MainActor
struct CommitFileListViewTests {
    /// 短提交、带正文提交与超长正文都经生产卡片同步排版，避免卡片高度依赖异步状态。
    @Test("整页提交卡片按正文增长并限制超长高度")
    func cardHeightFollowsContent() {
        let session = RepositorySession()
        let fileList = CommitFileListView(session: session, history: session.history)
        let short = measuredCard(fileList, message: "短标题")
        let body = measuredCard(
            fileList,
            message: "带正文的标题\n\n正文第一行\n正文第二行"
        )
        let longMessage = String(repeating: "超长正文的一行\n", count: 80)
        let long = measuredCard(fileList, message: "超长标题\n\n" + longMessage)
        let longer = measuredCard(
            fileList,
            message: "更长标题\n\n" + String(repeating: longMessage, count: 2)
        )

        #expect(short.height < body.height)
        #expect(body.height < long.height)
        #expect(long.height == longer.height)
        #expect(long.height < 240)
    }
}

// MARK: - Helpers

extension CommitFileListViewTests {
    /// 在固定宽度与有限高度下同步测量生产卡片。
    private func measuredCard(
        _ fileList: CommitFileListView,
        message: String
    ) -> CGSize {
        let commit = HistoryCommit(
            id: String(repeating: "a", count: 40),
            tree: String(repeating: "b", count: 40),
            parents: [],
            author: "Spooky",
            authorEmail: "spooky@example.invalid",
            authorDate: Date(timeIntervalSince1970: 0),
            committer: "Spooky",
            committerEmail: "spooky@example.invalid",
            commitDate: Date(timeIntervalSince1970: 0),
            message: message
        )

        let controller = NSHostingController(rootView: fileList.card(commit))
        let width: CGFloat = 320
        let height: CGFloat = 240

        return controller.sizeThatFits(in: CGSize(width: width, height: height))
    }
}
