import Foundation
import SpookyDomain
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - StructuredModelsTests

/// 结构化领域模型与表现层本地化器的边界测试：核对操作描述符日志脱敏、
/// 确认提示与撤销阻塞原因本地化渲染。
@MainActor
struct StructuredModelsTests {

    /// 操作描述符的诊断类别名不包含分支、远端或自定义文本等用户数据；
    /// 撤销阻塞原因与确认提示均由表现层按结构化枚举渲染。
    @Test("操作描述符日志脱敏、撤销阻塞原因与确认提示渲染")
    func operationDescriptorAndPrompts() {
        let secretBranch = "feature/secret-ticket-99"
        let checkout = OperationDescriptor.branch(.checkoutNamed(secretBranch))
        let undoCheckout = OperationDescriptor.undo(checkout)
        let custom = OperationDescriptor.custom("Private Custom Name")

        // 日志类别名只包含稳定操作分类，不泄漏敏感分支名或自定义文本
        #expect(checkout.logName == "branch")
        #expect(undoCheckout.logName == "undo.branch")
        #expect(custom.logName == "custom")
        #expect(!checkout.logName.contains(secretBranch))
        #expect(!custom.logName.contains("Private"))

        // 表现层渲染保留具名分支与撤销前缀
        let checkoutTitle = OperationLocalizer.title(of: checkout)
        let undoTitle = OperationLocalizer.title(of: undoCheckout)

        #expect(checkoutTitle == AppLocalization.text("branch.checkoutNamed", secretBranch))
        #expect(undoTitle == UndoManager().undoMenuTitle(forUndoActionName: checkoutTitle))

        // 全部撤销阻塞原因对应互异且非空的本地化说明
        let reasons = UndoBlockedReason.allCases.map(OperationLocalizer.undoBlockedReason)

        #expect(Set(reasons).count == UndoBlockedReason.allCases.count)
        #expect(reasons.allSatisfy { !$0.isEmpty })

        // 结构化确认提示按当前语言渲染标题、说明与主按钮
        let location = RepositoryLocation.remote(host: "spooky-test", path: "/srv/repo")
        let deletePrompt = PromptLocalizer.confirmation(
            for: .deleteRemoteFiles(paths: ["a.txt", "b.txt"], location: location)
        )

        #expect(deletePrompt.title == AppLocalization.text("files.delete.title"))
        #expect(deletePrompt.submitTitle == AppLocalization.text("files.delete"))
        #expect(deletePrompt.message.contains(location.displayPath))

        let lookupPrompt = PromptLocalizer.confirmation(
            for: .slowHistoryLookup(shortID: "12345678", threshold: 5000)
        )

        #expect(lookupPrompt.title == AppLocalization.text("history.reveal.slow"))
        #expect(lookupPrompt.message.contains("12345678"))
    }
}
