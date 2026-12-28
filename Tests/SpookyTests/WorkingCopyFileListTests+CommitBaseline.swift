import Foundation
import SpookyDomain
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Commit Baseline

extension WorkingCopyFileListTests {
    /// 修补模式在注释询问挂起期间 HEAD 推进后，立即执行与刷新后排队答复均不得改写新提交与撤销栈；
    /// 已入队的修补在排队期间 HEAD 推进（无论是否已刷新）同样必须被拦截并保留草稿。
    @Test("修补目标在注释询问或排队期间漂移时拒绝改写新 HEAD")
    func amendRejectsStaleHeadAcrossPromptAndQueuePaths() async throws {
        let harness = try await CommitBaselineHarness()
        defer { harness.cleanUp() }

        let session = harness.session
        try await harness.seedUndoEntry()
        let undoBefore = harness.undoIDs()

        // 1. 立即执行路径：注释询问挂起期间创建提交 B 并刷新，答复 `.keep` 须报 `staleSnapshot` 且不改写 B。
        try await verifyImmediateStaleAmend(in: harness, expectedUndo: undoBefore)

        // 2. 排队路径（刷新后在 Fetch 占队列时答复）：同样由入口门禁拦截，不入队且不改写 C。
        try await verifyPromptedQueuedStaleAmend(in: harness, expectedUndo: undoBefore)

        // 3. 排队路径（先入队再推进 HEAD）：覆盖出队门禁跳过（含外部手工刷新与依赖前序结束刷新）。
        try await verifyEnqueuedStaleAmend(in: harness, refreshesBeforeRelease: true, expectedUndo: undoBefore)
        try await verifyEnqueuedStaleAmend(in: harness, refreshesBeforeRelease: false, expectedUndo: undoBefore)

        // 4. 未刷新直达写事务门禁：注释弹窗挂起期间推进 HEAD 但不刷新，答复后由门禁 3 拦截并报 `staleSnapshot`。
        try await verifyUnrefreshedImmediateAmendHitsTransactionGate(in: harness, expectedUndo: undoBefore)

        await session.shutdown()
    }

    /// 注释弹窗取消不提交、弹窗挂起期间切仓忽略旧答复；目标 HEAD 与暂存基准未变时 `.keep` 与 `.remove` 均正常修补。
    @Test("修补注释询问的取消、切仓隔离与基准未变正常修补")
    func amendCommentPromptCancelSwitchAndUnchangedHeadSucceeds() async throws {
        let harness = try await CommitBaselineHarness()
        defer { harness.cleanUp() }

        let session = harness.session
        let headInitial = try await harness.head()

        // 1. 取消询问（不答复）：不发起写操作、草稿保留、未进入提交中状态。
        session.setAmend(true)
        session.commitSubject = "Cancelled amend"
        session.commitBody = "# note\nkeep draft"
        session.commit()

        let cancelledDecide = try #require(harness.takeCommentDecision())
        #expect(!session.isCommitting)
        #expect(session.writeTask == nil)
        #expect(session.commitSubject == "Cancelled amend" && session.commitBody == "# note\nkeep draft")

        // 2. 弹窗挂起期间切换仓库：随后答复旧回调必须被代次隔离，不触碰旧仓也不触碰新仓。
        let other = try await UndoSessionTests.Fixture()
        defer { other.remove() }
        await other.session.shutdown()

        let otherHeadBefore = try await other.head()
        session.display(other.location)
        session.refresh(full: true)
        await session.waitForRefresh()

        cancelledDecide(.keep)
        await session.writeTask?.value

        #expect(try await harness.head() == headInitial)
        #expect(try await other.head() == otherHeadBefore)

        // 3. 切回原仓并在目标 HEAD 未变时先后以 `.keep` 与 `.remove` 正常完成修补。
        session.display(harness.fixture.location)
        session.refresh(full: true)
        await session.waitForRefresh()

        try await verifyUnchangedAmend(in: harness, handling: .keep, expectedMessage: "Keep amend\n\n# kept\nbody")
        try await verifyUnchangedAmend(in: harness, handling: .remove, expectedMessage: "Remove amend\n\nbody")

        await session.shutdown()
    }

    /// 排队提交期间暂存内容替换、文件模式变更或未刷新直接新增暂存文件，均须阻止误提交并保留最新索引、草稿与撤销栈。
    @Test("排队提交在暂存内容、文件模式或未刷新索引漂移时拒绝执行")
    func queuedCommitRejectsStagedContentModeAndUnrefreshedIndexDrift() async throws {
        let harness = try await CommitBaselineHarness()
        defer { harness.cleanUp() }

        let session = harness.session
        try await harness.seedUndoEntry()
        let undoBefore = harness.undoIDs()

        // 1. 同路径内容替换 v1 -> v2（已刷新）：出队门禁跳过，HEAD 不变且索引保留 v2。
        try await verifyQueuedContentDrift(in: harness, expectedUndo: undoBefore)

        // 2. 同路径文件模式由 100644 变为 100755（已刷新）：出队门禁跳过，HEAD 不变且保留可执行模式。
        try await verifyQueuedModeDrift(in: harness, expectedUndo: undoBefore)

        // 3. 新增另一暂存文件但未触发会话刷新：写事务内门禁返回 `staleSnapshot`，保留新索引与草稿。
        try await verifyUnrefreshedIndexDrift(in: harness, expectedUndo: undoBefore)

        await session.shutdown()
    }

    /// 排队提交期间仅更新远端跟踪引用、修改工作区未暂存内容或新增未跟踪文件时，
    /// 原排队提交须正常执行且只执行一次，生成的新提交树严格对应用户确认时的暂存版本。
    @Test("排队期间仅更新远端引用或未暂存工作区时原提交正常执行一次")
    func queuedCommitSucceedsWhenOnlyRemoteRefsOrWorktreeChangesOccur() async throws {
        let harness = try await CommitBaselineHarness()
        defer { harness.cleanUp() }

        let session = harness.session

        // 暂存第一版 `"v1\n"` 并刷新会话。
        try harness.fixture.write("v1\n")
        _ = try await harness.fixture.runner.run(["add", "--", "a b.txt"])
        let headBefore = try await harness.head()

        session.refresh(full: true)
        await session.waitForRefresh()

        // 在裸远端仓由另一临时克隆推进提交，使即将放行的 Fetch 实际更新 `origin/main` 与 `ahead/behind`。
        let remoteHead = try await harness.pushPeerCommitToBareRemote()

        // 用 Fetch 占住队列并入队普通提交。
        try harness.gate.arm()
        session.quickFetch(remote: "origin")
        await harness.gate.arrival()

        session.commitSubject = "Commit v1 despite noise"
        session.commit()
        #expect(session.isCommitting)

        // 排队期间仅修改未暂存工作区内容并新增未跟踪文件，随后刷新会话。
        try harness.fixture.write("worktree-unstaged\n")
        let untracked = harness.fixture.directory.appending(path: "untracked-noise.txt")
        try Data("noise\n".utf8).write(to: untracked)
        session.refresh(full: true)
        await session.waitForRefresh()

        // 放行 Fetch，等待写队列与刷新结束。
        harness.gate.release()
        await until { session.engine.writeQueue.isIdle(harness.fixture.location) }
        await session.writeTask?.value
        await session.waitForRefresh()

        let headAfter = try await harness.head()
        let countOutput = try await harness.fixture.runner.run(["rev-list", "--count", "\(headBefore)..\(headAfter)"])
        let committedBlob = try await harness.fixture.runner.run(["show", "HEAD:a b.txt"])
        let fetchedRemote = try await harness.fixture.runner.run(["rev-parse", "refs/remotes/origin/main"])

        #expect(String(decoding: countOutput, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines) == "1")
        #expect(String(decoding: committedBlob, as: UTF8.self) == "v1\n")
        #expect(try harness.fixture.read() == "worktree-unstaged\n")
        #expect(FileManager.default.fileExists(atPath: untracked.path))
        #expect(String(decoding: fetchedRemote, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines) == remoteHead)
        #expect(!session.isCommitting)

        await session.shutdown()
    }

    /// `continueSequence` 与 `reword` 在注释询问挂起期间基准漂移时均拒绝推进并报告 `staleSnapshot`。
    @Test("继续序列与改写提交信息在注释询问挂起期间基准漂移时拒绝执行")
    func continueSequenceAndRewordRejectStaleBaselineDuringCommentPrompt() async throws {
        try await verifyContinueSequenceRejectsStaleIndex()
        try await verifyRewordRejectsStaleHead()
    }

    /// `Merge` 空提交确认弹窗挂起期间外部执行 `git merge --abort`（覆盖刷新后经门禁 1 与未刷新直达门禁 3 两种路径）时，
    /// 必须拒绝创建孤立单父空提交，保持 `HEAD` 不变并报告 `staleSnapshot`。
    @Test("合并空提交确认挂起期间外部中止合并时拒绝创建孤立空提交")
    func mergeEmptyCommitRejectsExternalMergeAbortAcrossRefreshedAndUnrefreshedPaths() async throws {
        try await verifyMergeEmptyCommitRejectsAbort(refreshesBeforeConfirm: true)
        try await verifyMergeEmptyCommitRejectsAbort(refreshesBeforeConfirm: false)
    }
}

// MARK: - Verification Steps

extension WorkingCopyFileListTests {
    /// 验证立即执行路径下注释弹窗挂起期间 HEAD 推进后的修补拦截与状态保留。
    private func verifyImmediateStaleAmend(
        in harness: CommitBaselineHarness,
        expectedUndo: [UUID]
    ) async throws {
        let session = harness.session
        harness.clearFailures()
        session.setAmend(true)
        session.commitSubject = "Amend intended for A"
        session.commitBody = "# comment\nbody for A"
        session.commit()

        let decide = try #require(harness.takeCommentDecision())
        let snapshotB = try await harness.commitExternally(content: "commit-b\n", subject: "Commit B")

        session.refresh(full: true)
        await session.waitForRefresh()

        decide(.keep)
        await session.writeTask?.value
        await until { session.engine.writeQueue.isIdle(harness.fixture.location) }

        try await harness.expectHeadUnchanged(snapshotB)
        #expect(harness.undoIDs() == expectedUndo)
        #expect(!session.isCommitting)
        #expect(session.commitSubject == "Amend intended for A" && session.commitBody == "# comment\nbody for A")
        #expect(harness.recordedFailures.last?.reason == .workingCopy(.staleSnapshot))
    }

    /// 验证刷新后在 Fetch 占队列时答复旧注释回调，同样被入口门禁拒绝且保留新 HEAD 与草稿。
    private func verifyPromptedQueuedStaleAmend(
        in harness: CommitBaselineHarness,
        expectedUndo: [UUID]
    ) async throws {
        let session = harness.session
        harness.clearFailures()
        session.resetCommittedMessage()
        session.setAmend(true)
        session.commitSubject = "Amend intended for B"
        session.commitBody = "# queued comment\nbody for B"
        session.commit()

        let decide = try #require(harness.takeCommentDecision())
        let snapshotC = try await harness.commitExternally(content: "commit-c\n", subject: "Commit C")

        session.refresh(full: true)
        await session.waitForRefresh()

        try harness.gate.arm()
        session.quickFetch(remote: "origin")
        await harness.gate.arrival()

        decide(.keep)
        harness.gate.release()
        await until { session.engine.writeQueue.isIdle(harness.fixture.location) }
        await session.writeTask?.value
        await session.waitForRefresh()

        try await harness.expectHeadUnchanged(snapshotC)
        #expect(harness.undoIDs() == expectedUndo)
        #expect(!session.isCommitting)
        #expect(session.commitSubject == "Amend intended for B" && session.commitBody == "# queued comment\nbody for B")
        #expect(harness.recordedFailures.last?.reason == .workingCopy(.staleSnapshot))
    }

    /// 验证 Fetch 占队列时先答复入队、排队期间再推进 HEAD（可选是否刷新）的拦截行为。
    private func verifyEnqueuedStaleAmend(
        in harness: CommitBaselineHarness,
        refreshesBeforeRelease: Bool,
        expectedUndo: [UUID]
    ) async throws {
        let session = harness.session
        let label = refreshesBeforeRelease ? "Refreshed" : "Unrefreshed"
        harness.clearFailures()
        session.resetCommittedMessage()
        session.setAmend(true)

        try harness.gate.arm()
        session.quickFetch(remote: "origin")
        await harness.gate.arrival()

        session.commitSubject = "Enqueued amend \(label)"
        session.commitBody = "# enqueued\nbody"
        session.commit()

        let decide = try #require(harness.takeCommentDecision())
        decide(.keep)
        #expect(session.isCommitting)

        let moved = try await harness.commitExternally(
            content: "moved-\(label)\n",
            subject: "External \(label)"
        )

        if refreshesBeforeRelease {
            session.refresh(full: true)
            await session.waitForRefresh()
        }

        harness.gate.release()
        await until { session.engine.writeQueue.isIdle(harness.fixture.location) }
        await session.writeTask?.value
        await until { !session.isCommitting }
        await session.waitForRefresh()

        try await harness.expectHeadUnchanged(moved)
        #expect(harness.undoIDs() == expectedUndo)
        #expect(session.commitSubject == "Enqueued amend \(label)" && session.commitBody == "# enqueued\nbody")
    }

    /// 验证注释询问挂起期间推进 HEAD 且未刷新时，答复后由写事务内门禁 3 拦截并报告 `staleSnapshot`。
    private func verifyUnrefreshedImmediateAmendHitsTransactionGate(
        in harness: CommitBaselineHarness,
        expectedUndo: [UUID]
    ) async throws {
        let session = harness.session
        harness.clearFailures()
        session.resetCommittedMessage()
        session.setAmend(true)
        session.commitSubject = "Amend before unrefreshed HEAD move"
        session.commitBody = "# gate3\nbody"
        session.commit()

        let decide = try #require(harness.takeCommentDecision())
        let moved = try await harness.commitExternally(
            content: "unrefreshed-head\n",
            subject: "Unrefreshed external commit"
        )

        // 故意不刷新会话，使答复越过主线程快照核对并直达写事务内门禁 3。
        decide(.keep)
        await session.writeTask?.value
        await until { !session.isCommitting }
        await session.waitForRefresh()

        try await harness.expectHeadUnchanged(moved)
        #expect(harness.undoIDs() == expectedUndo)
        #expect(session.commitSubject == "Amend before unrefreshed HEAD move" && session.commitBody == "# gate3\nbody")
        #expect(harness.recordedFailures.last?.reason == .workingCopy(.staleSnapshot))
    }

    /// 验证目标 HEAD 与暂存基准未变时，回答 `.keep` 或 `.remove` 均能完成修补并记入撤销栈。
    private func verifyUnchangedAmend(
        in harness: CommitBaselineHarness,
        handling: CommentHandling,
        expectedMessage: String
    ) async throws {
        let session = harness.session
        let undoCountBefore = harness.undoIDs().count
        let parts = expectedMessage.components(separatedBy: "\n\n")
        let subject = parts[0]

        session.commitResetDelay = .zero
        session.setAmend(true)
        session.commitSubject = subject
        session.commitBody = handling == .keep ? "# kept\nbody" : "# removed\nbody"
        session.commit()

        let decide = try #require(harness.takeCommentDecision())
        decide(handling)

        await session.writeTask?.value
        await session.waitForRefresh()
        await session.commitResetTask?.value

        let actual = String(
            decoding: try await harness.fixture.runner.run(["log", "-1", "--format=%B"]),
            as: UTF8.self
        )
        .trimmingCharacters(in: .whitespacesAndNewlines)

        #expect(actual == expectedMessage)
        #expect(harness.undoIDs().count == undoCountBefore + 1)
        #expect(!session.isCommitting)
    }

    /// 验证排队期间同路径内容由 v1 改为 v2 并刷新后，出队门禁跳过提交且保留索引 v2 与草稿。
    private func verifyQueuedContentDrift(
        in harness: CommitBaselineHarness,
        expectedUndo: [UUID]
    ) async throws {
        let session = harness.session
        try harness.fixture.write("v1\n")
        _ = try await harness.fixture.runner.run(["add", "--", "a b.txt"])
        let headBefore = try await harness.head()

        session.refresh(full: true)
        await session.waitForRefresh()

        try harness.gate.arm()
        session.quickFetch(remote: "origin")
        await harness.gate.arrival()

        session.commitSubject = "Commit meant for v1"
        session.commitBody = "v1 body"
        session.commit()
        #expect(session.isCommitting)

        try harness.fixture.write("v2\n")
        _ = try await harness.fixture.runner.run(["add", "--", "a b.txt"])
        session.refresh(full: true)
        await session.waitForRefresh()

        harness.gate.release()
        await until { session.engine.writeQueue.isIdle(harness.fixture.location) }
        await session.writeTask?.value
        await session.waitForRefresh()

        let indexed = String(decoding: try await harness.fixture.runner.run(["show", ":a b.txt"]), as: UTF8.self)
        #expect(try await harness.head() == headBefore)
        #expect(indexed == "v2\n")
        #expect(!session.isCommitting)
        #expect(session.commitSubject == "Commit meant for v1" && session.commitBody == "v1 body")
        #expect(harness.undoIDs() == expectedUndo)
    }

    /// 验证排队期间同路径文件模式由 100644 变为 100755 并刷新后，出队门禁跳过提交。
    private func verifyQueuedModeDrift(
        in harness: CommitBaselineHarness,
        expectedUndo: [UUID]
    ) async throws {
        let session = harness.session
        let headBefore = try await harness.head()

        try harness.gate.arm()
        session.quickFetch(remote: "origin")
        await harness.gate.arrival()

        session.commitSubject = "Commit before chmod"
        session.commit()
        #expect(session.isCommitting)

        let filePath = harness.fixture.directory.appending(path: "a b.txt").path
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: filePath)
        _ = try await harness.fixture.runner.run(["add", "--", "a b.txt"])
        session.refresh(full: true)
        await session.waitForRefresh()

        harness.gate.release()
        await until { session.engine.writeQueue.isIdle(harness.fixture.location) }
        await session.writeTask?.value
        await session.waitForRefresh()

        let stageInfo = String(
            decoding: try await harness.fixture.runner.run(["ls-files", "--stage", "--", "a b.txt"]),
            as: UTF8.self
        )

        #expect(try await harness.head() == headBefore)
        #expect(stageInfo.hasPrefix("100755 "))
        #expect(!session.isCommitting)
        #expect(session.commitSubject == "Commit before chmod")
        #expect(harness.undoIDs() == expectedUndo)
    }

    /// 验证未触发会话刷新直接新增暂存文件时，写事务内实时门禁 3 返回 `staleSnapshot` 且保留新索引。
    private func verifyUnrefreshedIndexDrift(
        in harness: CommitBaselineHarness,
        expectedUndo: [UUID]
    ) async throws {
        let session = harness.session
        harness.clearFailures()
        let headBefore = try await harness.head()

        // 队列空闲时外部新增暂存文件且故意不刷新会话，验证 `commit()` 直达写事务内门禁 3 拦截。
        try Data("extra\n".utf8).write(to: harness.fixture.directory.appending(path: "extra.txt"))
        _ = try await harness.fixture.runner.run(["add", "--", "extra.txt"])

        session.commitSubject = "Commit before extra staged file"
        session.commit()

        await session.writeTask?.value
        await until { !session.isCommitting }
        await session.waitForRefresh()

        let extraIndexed = String(
            decoding: try await harness.fixture.runner.run(["show", ":extra.txt"]),
            as: UTF8.self
        )

        #expect(try await harness.head() == headBefore)
        #expect(extraIndexed == "extra\n")
        #expect(session.commitSubject == "Commit before extra staged file")
        #expect(harness.recordedFailures.last?.reason == .workingCopy(.staleSnapshot))
        #expect(harness.undoIDs() == expectedUndo)
    }

    /// 验证 `continueSequence` 在注释询问挂起期间暂存索引变化（刷新与未刷新两种路径）均拒绝推进序列。
    private func verifyContinueSequenceRejectsStaleIndex() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)

        try Data("base\n".utf8).write(to: directory.appending(path: "x"))
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-q", "-m", "base"])

        _ = try await runner.run(["checkout", "-q", "-b", "side"])
        try Data("side1\n".utf8).write(to: directory.appending(path: "x"))
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-q", "-m", "one"])
        try Data("side2\n".utf8).write(to: directory.appending(path: "y"))
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-q", "-m", "two"])

        _ = try await runner.run(["checkout", "-q", "main"])
        try Data("main\n".utf8).write(to: directory.appending(path: "x"))
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-q", "-m", "main"])

        _ = try await runner.execute(["cherry-pick", "side~1", "side"], acceptedExitCodes: [1])
        try Data("resolved-v1\n".utf8).write(to: directory.appending(path: "x"))
        _ = try await runner.run(["add", "x"])

        let engine = SpookyEngine(
            persistence: UserDefaultsPersistence(defaults: MemoryDefaults()),
            fileWatcher: NoopFileWatcher()
        )
        defer { engine.core.close() }
        engine.appSettings.warnsCommitComments = true

        let session = RepositorySession(makeRunner: { _ in runner }, engine: engine)
        defer { session.close() }

        var decide: ((CommentHandling) -> Void)? = nil
        var failures: [CoreFailure] = []
        session.onCommentPrompt = { _, callback in decide = callback }
        session.onFailure = { failures.append($0) }

        session.display(location)
        session.refresh(full: true)
        await session.waitForRefresh()
        await until { session.context?.operation == .cherryPick }

        let headBefore = try await runner.run(["rev-parse", "HEAD"])
        session.setMessage("Edited step\n\n# comment")
        session.continueSequence()

        // 1. 挂起期间改暂存并刷新 -> 门禁 1 拦截。
        let firstDecide = try #require(decide)
        decide = nil

        try Data("resolved-v2\n".utf8).write(to: directory.appending(path: "x"))
        _ = try await runner.run(["add", "x"])
        session.refresh(full: true)
        await session.waitForRefresh()

        firstDecide(.keep)
        await session.writeTask?.value

        #expect(failures.last?.reason == .workingCopy(.staleSnapshot))
        #expect(try await runner.run(["rev-parse", "HEAD"]) == headBefore)
        #expect(session.context?.operation == .cherryPick)

        // 2. 挂起期间改暂存但不刷新 -> 门禁 3 写事务内拦截。
        failures.removeAll()
        session.continueSequence()
        let secondDecide = try #require(decide)

        try Data("resolved-v3\n".utf8).write(to: directory.appending(path: "x"))
        _ = try await runner.run(["add", "x"])

        secondDecide(.keep)
        await session.writeTask?.value
        await session.waitForRefresh()

        #expect(failures.last?.reason == .workingCopy(.staleSnapshot))
        #expect(try await runner.run(["rev-parse", "HEAD"]) == headBefore)
        #expect(session.context?.operation == .cherryPick)

        await session.shutdown()
    }

    /// 验证 `reword` 在注释询问挂起期间 HEAD 推进并刷新时，拒绝基于旧计划发起改写。
    private func verifyRewordRejectsStaleHead() async throws {
        let harness = try await CommitBaselineHarness()
        defer { harness.cleanUp() }

        let session = harness.session
        harness.clearFailures()
        let targetHead = try await harness.head()
        let plan = try await RepositoryRewrite(runner: harness.fixture.runner).plan(.reword(targetHead, message: ""))

        session.reword(plan, subject: "Reworded title", body: "# comment\nbody")
        let decide = try #require(harness.takeCommentDecision())

        let moved = try await harness.commitExternally(content: "reword-race\n", subject: "Moved head")
        session.refresh(full: true)
        await session.waitForRefresh()

        decide(.keep)
        await session.writeTask?.value
        await session.waitForRefresh()

        try await harness.expectHeadUnchanged(moved)
        #expect(harness.recordedFailures.last?.reason == .workingCopy(.staleSnapshot))

        await session.shutdown()
    }

    /// 验证无暂存差异的 `Merge` 空提交确认挂起期间外部 `git merge --abort` 后，
    /// 无论是否先刷新会话，确认答复均拒绝创建孤立空提交、`HEAD` 不变且上报 `staleSnapshot`。
    private func verifyMergeEmptyCommitRejectsAbort(refreshesBeforeConfirm: Bool) async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)

        try Data("base\n".utf8).write(to: directory.appending(path: "shared.txt"))
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-q", "-m", "base"])

        // 两侧分支对同一文件做出完全相同的改动，使 `git merge --no-commit --no-ff` 进入无暂存差异的 `Merge` 空提交态。
        _ = try await runner.run(["checkout", "-q", "-b", "side"])
        try Data("same\n".utf8).write(to: directory.appending(path: "shared.txt"))
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-q", "-m", "side same"])

        _ = try await runner.run(["checkout", "-q", "main"])
        try Data("same\n".utf8).write(to: directory.appending(path: "shared.txt"))
        _ = try await runner.run(["add", "--all"])
        _ = try await runner.run(["commit", "-q", "-m", "main same"])

        _ = try await runner.run(["merge", "--no-commit", "--no-ff", "side"])

        let engine = SpookyEngine(
            persistence: UserDefaultsPersistence(defaults: MemoryDefaults()),
            fileWatcher: NoopFileWatcher()
        )
        defer { engine.core.close() }
        engine.appSettings.warnsEmptyCommit = true
        engine.appSettings.warnsCommitComments = false

        let session = RepositorySession(makeRunner: { _ in runner }, engine: engine)
        defer { session.close() }

        var pendingEmptyCommit: EmptyCommitRequest? = nil
        var failures: [CoreFailure] = []
        session.onEmptyCommitPrompt = { pendingEmptyCommit = $0 }
        session.onFailure = { failures.append($0) }

        session.display(location)
        session.refresh(full: true)
        await session.waitForRefresh()
        await until { session.context?.operation == .merge }

        let headBefore = try await runner.run(["rev-parse", "HEAD"])
        #expect(session.commitsEmpty)
        #expect(session.canCommit)

        // 发起合并空提交，停在空提交确认弹窗。
        session.commit()
        let prompt = try #require(pendingEmptyCommit)
        #expect(!prompt.isSequence)

        // 弹窗挂起期间外部执行 `git merge --abort`（`HEAD` 与空索引指纹均未变，仅进行中操作消失）。
        _ = try await runner.run(["merge", "--abort"])

        if refreshesBeforeConfirm {
            session.refresh(full: true)
            await session.waitForRefresh()
            await until { session.context?.operation == nil }
        }

        // 用户点击保留空提交：刷新路径由门禁 1 拦截，未刷新路径直达门禁 3 拦截，绝不创建孤立单父空提交。
        prompt.commit()
        await session.writeTask?.value
        await until { !session.isCommitting }
        await session.waitForRefresh()

        #expect(try await runner.run(["rev-parse", "HEAD"]) == headBefore)
        #expect(failures.last?.reason == .workingCopy(.staleSnapshot))

        await session.shutdown()
    }
}

// MARK: - CommitBaselineHarness

/// 专用于提交与修补基准验收测试的隔离测试夹具。
@MainActor
private final class CommitBaselineHarness {
    /// 记录提交快照，供断言 HEAD、标题与提交树均未被改写。
    struct CommitSnapshot {
        /// 提交完整哈希。
        let oid: String

        /// 提交标题。
        let subject: String

        /// 提交树完整哈希。
        let tree: String
    }

    /// 临时仓库基础夹具。
    let fixture: UndoSessionTests.Fixture

    /// 裸远端仓库目录。
    let bare: URL

    /// 拦截 `fetch` 的确定性进程闸门。
    let gate: ProcessGate

    /// 隔离配置的无头引擎容器。
    let engine: SpookyEngine

    /// 被测仓库会话。
    let session: RepositorySession

    /// 会话经 `onFailure` 上报的全部失败记录（不受后续刷新清空 `session.failure` 影响）。
    private(set) var recordedFailures: [CoreFailure] = []

    /// 挂起中的注释行询问回调。
    private var pendingCommentDecision: ((CommentHandling) -> Void)? = nil

    /// 创建带裸远端、Fetch 闸门与注释询问拦截的隔离会话。
    init() async throws {
        let fixture = try await UndoSessionTests.Fixture()
        await fixture.session.shutdown()

        let bare = FileManager.default.temporaryDirectory
            .appending(path: "spooky-commit-baseline-remote-\(UUID().uuidString).git")

        _ = try await fixture.runner.run(["init", "-q", "--bare", "--initial-branch=main", bare.path])
        _ = try await fixture.runner.run(["remote", "add", "origin", bare.path])
        _ = try await fixture.runner.run(["push", "-q", "origin", "main"])

        let gate = try ProcessGate(in: fixture.directory.appending(path: ".git"))
        let runner = try fixture.gatedRunner(intercepting: "fetch", gate: gate)
        let engine = SpookyEngine(
            persistence: UserDefaultsPersistence(defaults: MemoryDefaults()),
            fileWatcher: NoopFileWatcher()
        )
        engine.appSettings.warnsCommitComments = true

        let session = RepositorySession(makeRunner: { _ in runner }, engine: engine)

        self.fixture = fixture
        self.bare = bare
        self.gate = gate
        self.engine = engine
        self.session = session

        session.onCommentPrompt = { [weak self] _, decide in
            self?.pendingCommentDecision = decide
        }
        session.onFailure = { [weak self] failure in
            self?.recordedFailures.append(failure)
        }

        session.display(fixture.location)
        session.refresh(full: true)
        await session.waitForRefresh()
    }

    /// 清空已记录的失败列表与会话当前失败状态。
    func clearFailures() {
        recordedFailures.removeAll()
        session.failure = nil
    }

    /// 取出并清空当前挂起的注释询问回调。
    func takeCommentDecision() -> ((CommentHandling) -> Void)? {
        let current = pendingCommentDecision
        pendingCommentDecision = nil
        return current
    }

    /// 返回当前撤销栈条目标识序列。
    func undoIDs() -> [UUID] {
        session.undoHistory?.undoEntries.map(\.id) ?? []
    }

    /// 返回当前 HEAD 哈希。
    func head() async throws -> String {
        try await fixture.head()
    }

    /// 通过会话执行一次普通提交，在撤销栈中留下基线条目以便后续核对栈不变性。
    func seedUndoEntry() async throws {
        try fixture.write("seeded\n")
        _ = try await fixture.runner.run(["add", "--", "a b.txt"])
        session.refresh(full: true)
        await session.waitForRefresh()

        session.commitResetDelay = .zero
        session.commitSubject = "Seed undo entry"
        session.commit()
        await session.writeTask?.value
        await session.waitForRefresh()
        await session.commitResetTask?.value

        #expect(!undoIDs().isEmpty)
    }

    /// 通过外部 Git 命令直接推进一个新提交并返回其完整快照。
    func commitExternally(content: String, subject: String) async throws -> CommitSnapshot {
        try fixture.write(content)
        _ = try await fixture.runner.run(["add", "--", "a b.txt"])
        _ = try await fixture.runner.run(["commit", "-q", "-m", subject])

        return CommitSnapshot(
            oid: try await fixture.head(),
            subject: subject,
            tree: try await revParse("HEAD^{tree}")
        )
    }

    /// 核对当前 HEAD 的哈希、标题与树对象与预期快照完全一致。
    func expectHeadUnchanged(_ expected: CommitSnapshot) async throws {
        let actualHead = try await fixture.head()
        let actualSubject = String(
            decoding: try await fixture.runner.run(["log", "-1", "--pretty=%s"]),
            as: UTF8.self
        )
        .trimmingCharacters(in: .whitespacesAndNewlines)
        let actualTree = try await revParse("HEAD^{tree}")

        #expect(actualHead == expected.oid)
        #expect(actualSubject == expected.subject)
        #expect(actualTree == expected.tree)
    }

    /// 从裸远端仓克隆到临时目录并推送一个新提交，用于验证 Fetch 仅更新远端引用时不误杀排队提交。
    func pushPeerCommitToBareRemote() async throws -> String {
        let peerDir = FileManager.default.temporaryDirectory
            .appending(path: "spooky-peer-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: peerDir) }

        _ = try await fixture.runner.run(["clone", "-q", bare.path, peerDir.path])

        let peerRunner = GitRunner(location: .local(path: peerDir.path))
        _ = try await peerRunner.run(["config", "--local", "user.name", "Peer"])
        _ = try await peerRunner.run(["config", "--local", "user.email", "peer@example.invalid"])
        try Data("remote-only\n".utf8).write(to: peerDir.appending(path: "remote.txt"))
        _ = try await peerRunner.run(["add", "remote.txt"])
        _ = try await peerRunner.run(["commit", "-q", "-m", "Peer remote commit"])
        _ = try await peerRunner.run(["push", "-q", "origin", "HEAD:main"])

        let oid = try await peerRunner.run(["rev-parse", "HEAD"])
        return String(decoding: oid, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// 释放闸门、关闭会话与引擎并删除全部临时目录。
    func cleanUp() {
        gate.release()
        session.close()
        engine.core.close()
        fixture.remove()
        try? FileManager.default.removeItem(at: bare)
    }

    /// 读取并裁剪单行 `rev-parse` 输出。
    private func revParse(_ revision: String) async throws -> String {
        let data = try await fixture.runner.run(["rev-parse", revision])
        return String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
    }
}
