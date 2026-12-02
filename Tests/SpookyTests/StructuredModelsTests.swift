import Foundation
import SpookyDomain
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - StructuredModelsTests

/// 结构化领域模型与表现层本地化器的边界测试：核对失败模型、操作描述符、日志脱敏、
/// 确认提示、撤销阻塞原因与 Activity 归档新旧格式兼容。
@MainActor
struct StructuredModelsTests {
    /// Git、远端连接、外部工具、托管服务与同步进度补充信息在核心层保留结构化原因与原始诊断，
    /// 表现层按统一规则渲染本地化标题、说明与原文。
    @Test("结构化核心错误与本地化渲染保持一致")
    func coreFailureAndLocalizer() {
        let location = RepositoryLocation.remote(host: "spooky-test", path: "/srv/app")

        // Git 索引锁失败保留诊断路径与原文，同时附带同步停止步骤说明
        let lockResult = GitCommandResult(
            arguments: ["push", "origin", "main"],
            standardOutput: Data(),
            standardError: Data("fatal: Unable to create '/srv/app/.git/index.lock': File exists.\n".utf8),
            terminationStatus: .exited(128),
            isCancelled: false
        )

        let gitError = GitError(result: lockResult, category: .indexLocked, diagnostic: "/srv/app/.git/index.lock")

        let gitFailure = CoreFailure(
            error: gitError,
            opening: false,
            location: location,
            writing: true,
            note: .syncStopped(.push, completed: [.fetch, .pull])
        )

        let localizedGit = FailureLocalizer.localize(gitFailure)

        #expect(gitFailure.kind == .git)
        #expect(gitFailure.diagnostic == "/srv/app/.git/index.lock")
        #expect(localizedGit.title == AppLocalization.text("error.indexLocked.title"))
        #expect(localizedGit.details.contains("index.lock"))

        let completed = ListFormatter.localizedString(
            byJoining: [OperationLocalizer.syncStep(.fetch), OperationLocalizer.syncStep(.pull)]
        )
        let expectedNote = AppLocalization.text("sync.stopped", OperationLocalizer.syncStep(.push), completed)

        #expect(localizedGit.message.hasPrefix(expectedNote))

        // 远端写操作中断与普通读取断线共用结构化类型，按写入标志区分提示文案
        let disconnect = RemoteConnectionError(.unavailable)
        let readFailure = CoreFailure(error: disconnect, opening: false, location: location, writing: false)
        let writeFailure = CoreFailure(error: disconnect, opening: false, location: location, writing: true)

        #expect(readFailure.isRemoteFailure && writeFailure.isRemoteFailure)
        #expect(FailureLocalizer.localize(readFailure).title == AppLocalization.text("remoteError.unavailable"))
        #expect(FailureLocalizer.localize(writeFailure).title == AppLocalization.text("remoteError.interruptedWrite"))

        // 外部工具未安装保留结构化工具名，托管服务错误保留服务端原文
        let missingTool = CoreFailure(
            error: ExternalToolLaunchError(diagnostic: "/usr/local/bin/ksdiff", missingToolName: "Kaleidoscope"),
            opening: false,
            location: nil
        )

        #expect(missingTool.kind == .environment)
        #expect(
            FailureLocalizer.localize(missingTool).title
                == AppLocalization.text("externalTool.error")
        )
        #expect(
            FailureLocalizer.localize(missingTool).details
                == AppLocalization.text("terminal.notInstalled", "Kaleidoscope")
        )

        let hostingFailure = CoreFailure(
            error: HostingError.notFound("Repository Not Found"),
            opening: false,
            location: location
        )

        #expect(hostingFailure.kind == .repository)
        #expect(FailureLocalizer.localize(hostingFailure).details == "Repository Not Found")
    }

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

    /// Activity 归档既能往返编解码新版结构化操作与状态，又能只读兼容升级前使用纯文本 `title` 与旧状态键的归档 JSON。
    @Test("Activity 归档兼容旧版纯文本标题与结构化往返")
    func activityArchiveCompatibility() throws {
        let location = RepositoryLocation.remote(host: "spooky-test", path: "/srv/repo")
        let started = Date(timeIntervalSince1970: 1_700_000_000)

        // 读取升级前旧归档 JSON（含纯文本 title 与旧状态键 "activity.finished"）
        let id = UUID()
        let legacyJSON = """
            {
              "id": "\(id.uuidString)",
              "kind": "remote",
              "target": {"transfer": "fetch", "remote": "origin"},
              "repository": {"remote": {"host": "spooky-test", "path": "/srv/repo"}},
              "title": "Legacy Fetch Title",
              "started": \(started.timeIntervalSinceReferenceDate),
              "state": "activity.finished",
              "stdout": "",
              "stderr": ""
            }
            """

        let legacyRecord = try JSONDecoder().decode(ActivityRecord.self, from: Data(legacyJSON.utf8))
        let restoredLegacy = RepositoryActivity(record: legacyRecord)

        #expect(legacyRecord.operation == nil)
        #expect(legacyRecord.legacyTitle == "Legacy Fetch Title")
        #expect(legacyRecord.status == .finished)
        #expect(restoredLegacy.title == "Legacy Fetch Title")
        #expect(restoredLegacy.status == .finished)

        // 旧同步步骤状态键同样兼容解码
        let stepStatus = try JSONDecoder().decode(ActivityStatus.self, from: Data(#""sync.step.push""#.utf8))

        #expect(stepStatus == .syncStep(.push))

        // 新版结构化记录往返编解码后保留操作描述符与状态，且不再写入冗余 legacyTitle
        let modernRecord = ActivityRecord(
            id: UUID(),
            kind: .remote,
            target: .push("origin", refspec: "refs/heads/main"),
            repository: location,
            operation: .sync(.push),
            legacyTitle: "Should Not Persist",
            started: started,
            status: .cancelled,
            stdout: Data("out\n".utf8),
            stderr: Data("err\n".utf8)
        )

        let encoded = try JSONEncoder().encode(modernRecord)
        let decoded = try JSONDecoder().decode(ActivityRecord.self, from: encoded)
        let rawJSON = String(decoding: encoded, as: UTF8.self)

        #expect(decoded.operation == .sync(.push))
        #expect(decoded.legacyTitle == nil)
        #expect(decoded.status == .cancelled)
        #expect(!rawJSON.contains("Should Not Persist"))
    }
}
