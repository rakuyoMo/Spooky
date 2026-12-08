import AppKit
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - PromptDialogTests

/// 仓库窗口与仓库管理里的询问：强制删除分支、子模块的三种询问、停止跟踪已忽略的文件、外部工具的覆盖、
/// 删除书签与应用身份档案都是骨架的确认版，核对随输入变化的标题与说明、主按钮、取消、备选按钮与勾选框。
@MainActor
struct PromptDialogTests { }

// MARK: - Helpers

extension PromptDialogTests {
    /// 等窗口挂上 sheet。
    static func attachedSheet(of window: NSWindow) async throws -> NSWindow {
        await until { window.attachedSheet != nil }

        return try #require(window.attachedSheet)
    }

    /// 强制删除这几个本地分支的询问，删除时报的是分支名不合法。
    private static func forceDeleteBranchesPrompt(
        _ branches: [String],
        in session: RepositorySession
    ) -> ConfirmationDialog {
        let offer = ForceDeletionOffer(
            branches: branches.map { "refs/heads/" + $0 },
            deletingUpstream: false,
            failure: .invalidName("topic")
        )

        return RepositoryWindowController.forceDeleteBranchesPrompt(offer, in: session) { }
    }

    /// 这几个资源键的文字。
    static func texts(_ keys: String...) -> [String] {
        keys.map { AppLocalization.text($0) }
    }
}
