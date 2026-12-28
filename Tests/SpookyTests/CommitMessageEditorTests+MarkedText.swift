import AppKit
import Foundation
import Observation
import os
import SpookyDomain
import SwiftUI
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Marked Text Tests

extension CommitMessageEditorTests {
    /// 提交标题与正文处于输入法组字态时，会话修订号推进、同帧连续输入与远端轮询刷新不得打断组字；
    /// 正常提交、取消、外部主动覆盖与切换仓库时，界面内容与绑定保持一致。
    @Test("提交标题与正文在组字期间抵御重绘并在外部改写或换仓时收敛")
    func commitEditorMarkedTextLifecycle() async throws {
        let (session, directory) = try await preparedCommitSession()

        defer {
            session.close()
            try? FileManager.default.removeItem(at: directory)
        }

        let window = SettingsWindowTests.host(WorkingCopyCommitView(session: session))
        let root = try #require(window.contentView)

        try verifySubjectMarkedTextAndRace(session: session, window: window, root: root)
        try verifyBodyMarkedTextPreserved(session: session, window: window, root: root)
        try await verifyLockingDuringMarkedText(session: session, window: window, root: root)
        try verifyExternalOverwriteAndAmend(session: session, window: window, root: root)
        try await verifyCompletionClosesOnExternalChange(session: session, window: window, root: root)
        try verifyRepositorySwitchClearsMarkedText(session: session, window: window, root: root)
    }

    /// 远端仓库轮询刷新持续更新会话状态时，正在进行的提交标题中文组字不被清空或打断。
    @Test("远端轮询刷新期间提交标题组字保持完整")
    func remotePollingPreservesMarkedText() async throws {
        let pollCount = OSAllocatedUnfairLock(initialState: 0)
        let status = WorkingCopyStatus(
            branch: BranchStatus(head: "main", oid: "1111111111111111111111111111111111111111"),
            entries: []
        )

        let session = RepositorySession(
            loadStatus: { _ in
                pollCount.withLock { $0 += 1 }
                return status
            },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )

        defer { session.close() }

        let remoteRepo = RepositoryLocation.remote(host: "loopback", path: "/tmp/spooky-remote-poll")
        session.display(remoteRepo)
        session.connectionState = .connected
        session.commitBody = "保持展开"

        let window = SettingsWindowTests.host(WorkingCopyCommitView(session: session))
        let root = try #require(window.contentView)
        let subject = try editor("commit-subject", in: root)

        #expect(window.makeFirstResponder(subject))

        // 先写入已上屏前缀，再进入输入法组字态
        subject.insertText("fix: ", replacementRange: NSRange(location: 0, length: 0))
        subject.setMarkedText(
            "远端轮询组字",
            selectedRange: NSRange(location: 6, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )

        #expect(subject.hasMarkedText())
        #expect(subject.string == "fix: 远端轮询组字")

        // 连续触发多轮远端状态刷新并强制 SwiftUI 执行视图更新
        for _ in 0 ..< 3 {
            session.refresh()
            await session.waitForRefresh()
            root.layoutSubtreeIfNeeded()

            #expect(subject.hasMarkedText())
            #expect(subject.string == "fix: 远端轮询组字")
            #expect(session.commitSubject == "fix: ")
        }

        #expect(pollCount.withLock { $0 } >= 3)
    }

    /// 评论框、自定义脚本编辑器与版本组合框在组字期间抵御父视图重绘，
    /// 外部主动改写绑定时立即收敛，且版本组合框不会把旧组字文本反写回绑定。
    @Test("评论框、脚本编辑器与版本组合框的组字保护与外部改写收敛")
    func siblingEditorsMarkedTextLifecycle() async throws {
        try await verifyCommentEditorMarkedText()
        try verifyScriptEditorMarkedText()
        try verifyRevisionComboBoxMarkedText()
    }

    /// 标题仅在跨越全空白与非空白边界时推进引擎修订号，正文编辑不推进修订号，同时 `canCommit` 始终保持准确。
    @Test("草稿输入按需推进引擎修订号并保持提交可用性一致")
    func commitDraftRevisionSuppressionAndAvailability() async throws {
        let (session, directory) = try await preparedCommitSession()

        defer {
            session.close()
            try? FileManager.default.removeItem(at: directory)
        }

        // 制造一处已暂存改动，使 `canCommit` 仅由标题是否非空决定
        try Data("staged\n".utf8).write(to: directory.appending(path: "a.txt"))
        session.refresh(full: true)
        await session.waitForRefresh()
        session.stageAll(staged: true)
        await session.writeTask?.value
        await session.waitForRefresh()

        session.setMessage("")
        #expect(!session.canCommit)

        // 全空白之间变化不推进修订号
        let blankRev = session.engineStateRevision
        session.commitSubject = "   \t"
        #expect(session.engineStateRevision == blankRev)
        #expect(!session.canCommit)

        // 跨越全空白 → 非空白边界时推进修订号，按钮变为可用
        session.commitSubject = "fix"
        #expect(session.engineStateRevision == blankRev + 1)
        #expect(session.canCommit)

        // 非空白之间继续输入不推进修订号
        let nonBlankRev = session.engineStateRevision
        session.commitSubject = "fix: 继续输入标题"
        #expect(session.engineStateRevision == nonBlankRev)
        #expect(session.canCommit)

        // 正文编辑不推进修订号，但内容已同步到底层引擎
        session.commitBody = "新增正文内容"
        #expect(session.engineStateRevision == nonBlankRev)
        #expect(session.engineHandle.commitDraftState.commitBody == "新增正文内容")

        // 跨越非空白 → 全空白边界时推进修订号，按钮恢复不可用
        session.commitSubject = "  "
        #expect(session.engineStateRevision == nonBlankRev + 1)
        #expect(!session.canCommit)
    }
}

// MARK: - Commit Editor Steps

extension CommitMessageEditorTests {
    /// 核对标题组字保护、同帧连续输入竞态、正常提交（`insertText` 与 `unmarkText`）及取消（`Esc`）。
    private func verifySubjectMarkedTextAndRace(
        session: RepositorySession,
        window: NSWindow,
        root: NSView
    ) throws {
        let subject = try editor("commit-subject", in: root)

        #expect(window.makeFirstResponder(subject))

        // 1. 已上屏前缀 + 组字期间，父视图因修订号推进重绘不打断组字
        subject.insertText("fix: ", replacementRange: NSRange(location: 0, length: 0))
        subject.setMarkedText(
            "微信输入法",
            selectedRange: NSRange(location: 5, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )

        session.bumpEngineRevision()
        root.layoutSubtreeIfNeeded()
        window.layoutIfNeeded()

        #expect(subject.hasMarkedText())
        #expect(subject.string == "fix: 微信输入法")
        #expect(session.commitSubject == "fix: ")

        // 2. 按 Esc 取消组字后回到已上屏前缀
        subject.setMarkedText(
            "",
            selectedRange: NSRange(location: 0, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )
        root.layoutSubtreeIfNeeded()

        #expect(!subject.hasMarkedText())
        #expect(subject.string == "fix: ")
        #expect(session.commitSubject == "fix: ")

        // 3. 同帧连续输入竞态：insertText 之后未刷新布局即进入下一轮 setMarkedText
        session.setMessage("")
        root.layoutSubtreeIfNeeded()

        subject.insertText("修复", replacementRange: NSRange(location: 0, length: 0))
        subject.setMarkedText(
            "w",
            selectedRange: NSRange(location: 1, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )
        root.layoutSubtreeIfNeeded()

        #expect(subject.hasMarkedText())
        #expect(subject.string == "修复w")
        #expect(session.commitSubject == "修复")

        // 4. 通过 insertText 正常提交候选词
        subject.insertText("微信", replacementRange: subject.markedRange())
        root.layoutSubtreeIfNeeded()

        #expect(!subject.hasMarkedText())
        #expect(subject.string == "修复微信")
        #expect(session.commitSubject == "修复微信")

        // 5. 通过 unmarkText 提交当前组字文本
        subject.setMarkedText(
            "完成",
            selectedRange: NSRange(location: 2, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )
        subject.unmarkText()
        root.layoutSubtreeIfNeeded()

        #expect(!subject.hasMarkedText())
        #expect(subject.string == "修复微信完成")
        #expect(session.commitSubject == "修复微信完成")
    }

    /// 核对正文框在组字期间抵御父视图重绘，并在提交候选词后同步到绑定。
    private func verifyBodyMarkedTextPreserved(
        session: RepositorySession,
        window: NSWindow,
        root: NSView
    ) throws {
        session.commitBody = "初始正文"
        root.layoutSubtreeIfNeeded()

        let body = try editor("commit-body", in: root)

        #expect(window.makeFirstResponder(body))

        body.setSelectedRange(NSRange(location: body.string.utf16.count, length: 0))
        body.setMarkedText(
            "补充说明",
            selectedRange: NSRange(location: 4, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )

        session.bumpEngineRevision()
        root.layoutSubtreeIfNeeded()

        #expect(body.hasMarkedText())
        #expect(body.string == "初始正文补充说明")
        #expect(session.commitBody == "初始正文")

        body.insertText("完毕", replacementRange: body.markedRange())
        root.layoutSubtreeIfNeeded()

        #expect(!body.hasMarkedText())
        #expect(body.string == "初始正文完毕")
        #expect(session.commitBody == "初始正文完毕")
    }

    /// 核对组字态下提交区进入只读锁定（模拟发起提交）再恢复可编辑（模拟提交失败）时，
    /// 未上屏组字不会通过重入回调污染草稿绑定，文本框内容收敛回已确认前缀。
    private func verifyLockingDuringMarkedText(
        session: RepositorySession,
        window: NSWindow,
        root: NSView
    ) async throws {
        session.setMessage("fix: \n\n正文：")
        root.layoutSubtreeIfNeeded()

        let subject = try editor("commit-subject", in: root)
        let body = try editor("commit-body", in: root)

        // 标题处于组字态时进入只读锁定
        #expect(window.makeFirstResponder(subject))
        subject.setSelectedRange(NSRange(location: subject.string.utf16.count, length: 0))
        subject.setMarkedText(
            "组字",
            selectedRange: NSRange(location: 2, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )
        #expect(subject.hasMarkedText())

        session.isCommitting = true
        root.layoutSubtreeIfNeeded()
        await until { window.firstResponder !== subject }

        #expect(!subject.isEditable)
        #expect(!subject.hasMarkedText())
        #expect(subject.string == "fix: ")
        #expect(session.commitSubject == "fix: ")

        // 模拟提交失败后恢复可编辑，草稿保持未污染的已确认前缀
        session.isCommitting = false
        root.layoutSubtreeIfNeeded()

        #expect(subject.isEditable)
        #expect(subject.string == "fix: ")
        #expect(session.commitSubject == "fix: ")

        // 正文处于组字态时进入只读锁定同样收敛回已确认前缀
        #expect(window.makeFirstResponder(body))
        body.setSelectedRange(NSRange(location: body.string.utf16.count, length: 0))
        body.setMarkedText(
            "草稿",
            selectedRange: NSRange(location: 2, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )
        #expect(body.hasMarkedText())

        session.isCommitting = true
        root.layoutSubtreeIfNeeded()
        await until { window.firstResponder !== body }

        #expect(!body.isEditable)
        #expect(!body.hasMarkedText())
        #expect(body.string == "正文：")
        #expect(session.commitBody == "正文：")

        session.isCommitting = false
        root.layoutSubtreeIfNeeded()
    }

    /// 核对组字期间发生外部强制改写（`setMessage` 与 `Amend`）时立即覆盖文本框并清除组字态。
    private func verifyExternalOverwriteAndAmend(
        session: RepositorySession,
        window: NSWindow,
        root: NSView
    ) throws {
        let subject = try editor("commit-subject", in: root)
        let body = try editor("commit-body", in: root)

        #expect(window.makeFirstResponder(subject))

        subject.setSelectedRange(NSRange(location: subject.string.utf16.count, length: 0))
        subject.setMarkedText(
            "待覆盖组字",
            selectedRange: NSRange(location: 5, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )
        #expect(subject.hasMarkedText())

        // 外部改写提交信息：立即覆盖并退出组字态
        session.setMessage("chore: 外部覆盖\n\n新正文")
        root.layoutSubtreeIfNeeded()

        #expect(!subject.hasMarkedText())
        #expect(subject.string == "chore: 外部覆盖")
        #expect(body.string == "新正文")

        // 外部覆盖之后再收到取消组字信号，不得回退为旧文本
        subject.setMarkedText(
            "",
            selectedRange: NSRange(location: 0, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )
        root.layoutSubtreeIfNeeded()

        #expect(subject.string == "chore: 外部覆盖")
        #expect(session.commitSubject == "chore: 外部覆盖")

        // 组字期间勾选 Amend：立即载入上一条提交标题并清除组字态
        subject.setSelectedRange(NSRange(location: subject.string.utf16.count, length: 0))
        subject.setMarkedText(
            "修补前组字",
            selectedRange: NSRange(location: 5, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )
        #expect(subject.hasMarkedText())

        session.setAmend(true)
        root.layoutSubtreeIfNeeded()

        #expect(session.amend)
        #expect(!subject.hasMarkedText())
        #expect(subject.string == "初始提交")

        // 外部改写的新文本恰好与当前未上屏组字同名时，仍须退出组字态，避免后续取消误清空
        session.setAmend(false)
        session.setMessage("")
        root.layoutSubtreeIfNeeded()

        subject.setMarkedText(
            "同名覆盖",
            selectedRange: NSRange(location: 4, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )
        #expect(subject.hasMarkedText())

        session.setMessage("同名覆盖")
        root.layoutSubtreeIfNeeded()

        #expect(!subject.hasMarkedText())
        #expect(subject.string == "同名覆盖")

        subject.setMarkedText(
            "",
            selectedRange: NSRange(location: 0, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )
        #expect(subject.string == "同名覆盖")
    }

    /// 核对补全弹窗显示期间发生外部改写时，弹窗立即关闭。
    private func verifyCompletionClosesOnExternalChange(
        session: RepositorySession,
        window: NSWindow,
        root: NSView
    ) async throws {
        session.setAmend(false)
        session.setMessage("")
        root.layoutSubtreeIfNeeded()

        let subject = try editor("commit-subject", in: root)
        let coordinator = try #require(subject.delegate as? CommitMessageEditor.Coordinator)

        #expect(window.makeFirstResponder(subject))

        // 输入 `c:` 触发最近提交补全弹窗
        subject.insertText("c:", replacementRange: NSRange(location: 0, length: 0))
        await until { coordinator.panel.isVisible }

        // 外部改写提交信息后，补全弹窗必须关闭
        session.setMessage("feat: 外部替换关闭补全")
        root.layoutSubtreeIfNeeded()

        #expect(!coordinator.panel.isVisible)
        #expect(subject.string == "feat: 外部替换关闭补全")
    }

    /// 核对切换仓库边界：两仓草稿均为空时，前一个仓库遗留的未提交组字在换仓后立即清空。
    private func verifyRepositorySwitchClearsMarkedText(
        session: RepositorySession,
        window: NSWindow,
        root: NSView
    ) throws {
        session.setAmend(false)
        session.setMessage("")
        root.layoutSubtreeIfNeeded()

        let subject = try editor("commit-subject", in: root)

        #expect(window.makeFirstResponder(subject))

        subject.setMarkedText(
            "草稿",
            selectedRange: NSRange(location: 2, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )

        #expect(subject.hasMarkedText())
        #expect(subject.string == "草稿")
        #expect(session.commitSubject.isEmpty)

        // 切换到同样空草稿的另一个本地临时目录
        let otherDirectory = try FileViewsTests.temporaryDirectory()

        defer {
            try? FileManager.default.removeItem(at: otherDirectory)
        }

        let other = RepositoryLocation.local(path: otherDirectory.path)
        session.display(other)
        root.layoutSubtreeIfNeeded()

        #expect(session.commitSubject.isEmpty)
        #expect(!subject.hasMarkedText())
        #expect(subject.string.isEmpty)
    }
}

// MARK: - Sibling Editors Steps

extension CommitMessageEditorTests {
    /// 核对 `PullRequestCommentEditor` 的组字保护、外部改写收敛及补全弹窗关闭。
    private func verifyCommentEditorMarkedText() async throws {
        let model = EditorTestModel()
        let window = SettingsWindowTests.host(CommentEditorHarness(model: model))
        let root = try #require(window.contentView)
        let textView = try #require(SettingsWindowTests.subviews(NSTextView.self, in: root).first)
        let coordinator = try #require(textView.delegate as? PullRequestCommentEditor.Coordinator)

        #expect(window.makeFirstResponder(textView))

        textView.insertText("评论：", replacementRange: NSRange(location: 0, length: 0))
        textView.setMarkedText(
            "中文组字",
            selectedRange: NSRange(location: 4, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )

        // 父视图重绘不打断组字
        model.tick += 1
        root.layoutSubtreeIfNeeded()

        #expect(textView.hasMarkedText())
        #expect(textView.string == "评论：中文组字")
        #expect(model.text == "评论：")

        // 外部改写立即生效并退出组字态
        model.text = "外部重置评论"
        root.layoutSubtreeIfNeeded()

        #expect(!textView.hasMarkedText())
        #expect(textView.string == "外部重置评论")
        #expect(model.text == "外部重置评论")

        // 触发提及补全弹窗后发生外部改写，弹窗立即关闭
        model.text = ""
        root.layoutSubtreeIfNeeded()

        textView.insertText("@al", replacementRange: NSRange(location: 0, length: 0))
        await until { coordinator.panel.isVisible }

        model.text = "清空并关闭补全"
        root.layoutSubtreeIfNeeded()

        #expect(!coordinator.panel.isVisible)
        #expect(textView.string == "清空并关闭补全")
    }

    /// 核对 `ScriptTextEditor` 的组字保护与外部改写收敛。
    private func verifyScriptEditorMarkedText() throws {
        let model = EditorTestModel()
        let window = SettingsWindowTests.host(ScriptEditorHarness(model: model))
        let root = try #require(window.contentView)
        let textView = try #require(SettingsWindowTests.subviews(NSTextView.self, in: root).first)

        #expect(window.makeFirstResponder(textView))

        textView.insertText("echo ", replacementRange: NSRange(location: 0, length: 0))
        textView.setMarkedText(
            "中文参数",
            selectedRange: NSRange(location: 4, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )

        model.tick += 1
        root.layoutSubtreeIfNeeded()

        #expect(textView.hasMarkedText())
        #expect(textView.string == "echo 中文参数")
        #expect(model.text == "echo ")

        model.text = "git status"
        root.layoutSubtreeIfNeeded()

        #expect(!textView.hasMarkedText())
        #expect(textView.string == "git status")
        #expect(model.text == "git status")
    }

    /// 核对 `RevisionComboBox` 的组字保护，以及外部改写时不因重入回调污染绑定。
    private func verifyRevisionComboBoxMarkedText() throws {
        let model = EditorTestModel()
        let window = SettingsWindowTests.host(RevisionComboBoxHarness(model: model))
        let root = try #require(window.contentView)
        let box = try #require(SettingsWindowTests.subviews(NSComboBox.self, in: root).first)

        #expect(window.makeFirstResponder(box))

        let fieldEditor = try #require(box.currentEditor() as? NSTextView)

        fieldEditor.insertText("feat/", replacementRange: NSRange(location: 0, length: 0))
        fieldEditor.setMarkedText(
            "中文分支",
            selectedRange: NSRange(location: 4, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )

        model.tick += 1
        root.layoutSubtreeIfNeeded()

        #expect(fieldEditor.hasMarkedText())
        #expect(fieldEditor.string == "feat/中文分支")
        #expect(model.text == "feat/")

        // 外部改写：控件收敛为新值，且不会在赋值中途把旧组字文本反写回绑定
        model.text = "main"
        root.layoutSubtreeIfNeeded()

        let currentEditor = box.currentEditor() as? NSTextView
        #expect(!(currentEditor?.hasMarkedText() ?? false))
        #expect(box.stringValue == "main")
        #expect(model.text == "main")

        // 组字态下从下拉列表选中候选：选值不被旧组字的 unmarkText 重入回调回滚
        model.text = ""
        root.layoutSubtreeIfNeeded()

        let selectionEditor = try #require(box.currentEditor() as? NSTextView)
        selectionEditor.insertText("feat/", replacementRange: NSRange(location: 0, length: 0))
        selectionEditor.setMarkedText(
            "中文",
            selectedRange: NSRange(location: 2, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )
        #expect(selectionEditor.hasMarkedText())
        #expect(model.text == "feat/")

        box.selectItem(at: 1)
        root.layoutSubtreeIfNeeded()

        let settledEditor = box.currentEditor() as? NSTextView
        #expect(!(settledEditor?.hasMarkedText() ?? false))
        #expect(model.text == "develop")
        #expect(box.stringValue == "develop")
        #expect((settledEditor?.string ?? box.stringValue) == "develop")

        // 下拉选中完成后继续键入仍正常写回绑定
        if let settledEditor {
            settledEditor.setSelectedRange(NSRange(location: settledEditor.string.utf16.count, length: 0))
            settledEditor.insertText("-v2", replacementRange: settledEditor.selectedRange())
            root.layoutSubtreeIfNeeded()
            #expect(model.text == "develop-v2")
        }

        // 已选中 “develop” 后在末尾进入组字态，再次重选同一项时仍收敛为 “develop”，不被废弃组字回滚
        box.selectItem(at: 1)
        root.layoutSubtreeIfNeeded()
        #expect(box.indexOfSelectedItem == 1)
        #expect(model.text == "develop")

        let reselectEditor = try #require(box.currentEditor() as? NSTextView)
        reselectEditor.setSelectedRange(NSRange(location: reselectEditor.string.utf16.count, length: 0))
        reselectEditor.setMarkedText(
            "中文",
            selectedRange: NSRange(location: 2, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0)
        )
        #expect(reselectEditor.hasMarkedText())
        #expect(box.indexOfSelectedItem == 1)

        // 传入不存在的候选项时直接放行，不破坏当前组字态，也不污染绑定
        box.selectItem(withObjectValue: "nonexistent")
        root.layoutSubtreeIfNeeded()

        #expect(reselectEditor.hasMarkedText())
        #expect(reselectEditor.string == "develop中文")
        #expect(model.text == "develop")

        box.selectItem(at: 1)
        root.layoutSubtreeIfNeeded()

        let finalEditor = box.currentEditor() as? NSTextView
        #expect(!(finalEditor?.hasMarkedText() ?? false))
        #expect(model.text == "develop")
        #expect(box.stringValue == "develop")
        #expect((finalEditor?.string ?? box.stringValue) == "develop")
    }
}

// MARK: - Helpers

extension CommitMessageEditorTests {
    /// 创建带一次已有提交的临时仓库会话，供 `Amend` 与换仓边界测试使用。
    private func preparedCommitSession() async throws -> (RepositorySession, URL) {
        let directory = try FileViewsTests.temporaryDirectory()
        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)

        try Data("hello\n".utf8).write(to: directory.appending(path: "a.txt"))
        _ = try await runner.run(["add", "-A"])
        _ = try await runner.run(["commit", "-q", "-m", "初始提交"])

        let session = RepositorySession(
            makeRunner: { _ in runner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )

        session.display(location)
        session.refresh(full: true)
        await session.waitForRefresh()

        session.commitBody = "初始正文"
        return (session, directory)
    }

    /// 按辅助功能标识查找提交信息文本视图。
    private func editor(_ identifier: String, in root: NSView) throws -> CommitMessageTextView {
        try #require(
            SettingsWindowTests.subviews(CommitMessageTextView.self, in: root)
                .first { $0.accessibilityIdentifier() == identifier }
        )
    }
}

// MARK: - EditorTestModel

/// 供同类编辑器测试驱动绑定变更与无关父视图重绘的模型。
@MainActor
@Observable
private final class EditorTestModel {
    /// 编辑器绑定的文本。
    var text = ""

    /// 每次递增仅触发父视图重绘，不改变绑定文本。
    var tick = 0
}

// MARK: - CommentEditorHarness

/// 承载 `PullRequestCommentEditor` 的测试视图。
private struct CommentEditorHarness: View {
    /// 测试状态模型。
    @Bindable
    var model: EditorTestModel

    /// 读取 `tick` 以在测试中精确触发父视图重绘。
    var body: some View {
        VStack {
            Text("\(model.tick)")
            PullRequestCommentEditor(text: $model.text, label: "comment") { query in
                guard query.hasPrefix("al") else {
                    return []
                }

                return [
                    CommitCompletion(
                        id: "alice",
                        content: .file("@alice"),
                        insertion: "@alice "
                    ),
                ]
            }
            .frame(width: 320, height: 120)
        }
    }
}

// MARK: - ScriptEditorHarness

/// 承载 `ScriptTextEditor` 的测试视图。
private struct ScriptEditorHarness: View {
    /// 测试状态模型。
    @Bindable
    var model: EditorTestModel

    /// 读取 `tick` 以在测试中精确触发父视图重绘。
    var body: some View {
        VStack {
            Text("\(model.tick)")
            ScriptTextEditor(text: $model.text, label: "script")
                .frame(width: 320, height: 120)
        }
    }
}

// MARK: - RevisionComboBoxHarness

/// 承载 `RevisionComboBox` 的测试视图。
private struct RevisionComboBoxHarness: View {
    /// 测试状态模型。
    @Bindable
    var model: EditorTestModel

    /// 读取 `tick` 以在测试中精确触发父视图重绘。
    var body: some View {
        VStack {
            Text("\(model.tick)")
            RevisionComboBox(
                text: $model.text,
                items: ["main", "develop"],
                label: "revision"
            )
            .frame(width: 240, height: 26)
        }
    }
}
