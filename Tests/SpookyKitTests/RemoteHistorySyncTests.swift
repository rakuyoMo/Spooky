import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RemoteHistorySyncTests

/// M4 服务器验收只在显式启用时访问 spooky-test 的独立测试目录。
@Suite(.serialized, .enabled(if: ProcessInfo.processInfo.environment["SPOOKY_REMOTE_TESTS"] == "1"))
struct RemoteHistorySyncTests {
    /// 两个工作区和裸仓库都在 B 上，验证操作没有落到 A 的文件系统。
    @Test("服务器历史、分支、首次发布、Fetch、Pull 与 Push")
    func dailyFlow() async throws {
        let fixture = try await RemoteFixture.create()
        let remote = fixture.connection()
        let otherPath = fixture.root + "/other"
        let otherRemote = RemoteConnection(
            host: "spooky-test",
            path: otherPath,
            configuration: RemoteFixture.configuration
        )

        do {
            let location = try await remote.open().location
            let runner = GitRunner(location: location, remote: remote)
            let refs = RepositoryReferences(runner: runner)
            let sync = RepositorySync(runner: runner)
            let files = RepositoryFiles(runner: runner)
            let working = WorkingCopyOperations(runner: runner)
            let bare = fixture.root + "/remote.git"
            _ = try await runner.run(["init", "--bare", bare])
            _ = try await runner.run(["remote", "add", "origin", bare])
            try await files.write(Data("base\n".utf8), to: location.path + "/你好 [*].txt")
            try await working.stageAll(staged: true)
            try await working.commit(subject: "服务器根提交", body: "完整正文")
            try await refs.create(name: "topic/远端", startingAt: "HEAD", track: false, checkout: true)
            try await files.write(Data("base\nbranch\n".utf8), to: location.path + "/你好 [*].txt")
            try await working.stageAll(staged: true)
            try await working.commit(subject: "分支提交", body: "")
            try await refs.checkout("refs/heads/main")
            guard case .clean = try await sync.previewMerge("refs/heads/topic/远端") else {
                throw RepositoryReadError.malformedOutput("merge preview")
            }
            var options = MergeOptions()
            options.alwaysCreateCommit = true
            try await sync.merge("refs/heads/topic/远端", options: options)
            let history = RepositoryHistory(runner: runner)
            let head = try await refs.resolve("HEAD")
            let page = try await history.page(roots: [head], limit: 2)
            #expect(page.commits.count == 2 && page.hasMore)
            #expect(page.commits.first?.parents.count == 2)
            let change = try #require(try await history.changes(in: head).first)
            #expect(change.path == "你好 [*].txt")
            let commitDiff = try await history.diff(in: head, file: change)
            #expect(!(commitDiff.diff?.files.first?.hunks.isEmpty ?? true))
            _ = try await sync.push(branch: "main", remote: "origin", destination: "main", setUpstream: true)
            _ = try await runner.run(["clone", "-b", "main", bare, otherPath])
            let otherLocation = try await otherRemote.open().location
            let other = GitRunner(location: otherLocation, remote: otherRemote)
            _ = try await other.run(["config", "--local", "user.name", "Other"])
            _ = try await other.run(["config", "--local", "user.email", "other@example.invalid"])
            _ = try await other.run(["config", "--local", "commit.gpgSign", "false"])
            _ = try await other.run(["commit", "--allow-empty", "-m", "another workspace"])
            _ = try await RepositorySync(runner: other)
                .push(branch: "main", remote: "origin", destination: "main", setUpstream: false)
            _ = try await sync.fetch(prune: true)
            #expect(try await runner.status().branch.behind == 1)
            try await sync.pull(rebase: false)
            #expect(try await refs.resolve("HEAD") == RepositoryReferences(runner: other).resolve("HEAD"))
            _ = try await runner.run(["commit", "--allow-empty", "-m", "local side"])
            _ = try await other.run(["commit", "--allow-empty", "-m", "other side"])
            _ = try await RepositorySync(runner: other)
                .push(branch: "main", remote: "origin", destination: "main", setUpstream: false)
            try await sync.pull(rebase: true)
            _ = try await sync.push(branch: "main", remote: "origin", destination: "main", setUpstream: false)
            #expect(try await runner.status().entries.isEmpty)
            #expect(try await runner.status().branch.ahead == 0)
            try await refs.delete(["refs/heads/topic/远端"])
            await otherRemote.close()
            await remote.close()
            try await fixture.remove()
        } catch {
            if let error = error as? GitError { Issue.record(Comment(rawValue: error.message)) }
            await otherRemote.close()
            await remote.close()
            try await fixture.remove()
            throw error
        }
    }

    /// 关闭专属主连接时写入不能自动重试，重连后保留实际未推送状态。
    @Test("服务器推送取消与主连接中断")
    func cancellationAndDisconnect() async throws {
        let fixture = try await RemoteFixture.create()
        let remote = fixture.connection()

        do {
            let location = try await remote.open().location
            let runner = GitRunner(location: location, remote: remote)
            let sync = RepositorySync(runner: runner)
            let bare = fixture.root + "/remote.git"
            _ = try await runner.run(["init", "--bare", bare])
            _ = try await runner.run(["remote", "add", "origin", bare])
            _ = try await runner.run(["commit", "--allow-empty", "-m", "root"])
            _ = try await sync.push(branch: "main", remote: "origin", destination: "main", setUpstream: true)
            let hook = bare + "/hooks/pre-receive"
            try await RepositoryFiles(runner: runner)
                .write(Data("#!/bin/sh\necho SPOOKY_WAITING >&2\nsleep 30\n".utf8), to: hook)
            _ = try await RemoteFixture.raw(["chmod", "700", hook])
            _ = try await runner.run(["commit", "--allow-empty", "-m", "pending"])

            for disconnect in [false, true] {
                let (events, continuation) = AsyncStream<GitOutputEvent>.makeStream()
                let task = Task {
                    defer { continuation.finish() }
                    return try await sync.push(
                        branch: "main",
                        remote: "origin",
                        destination: "main",
                        setUpstream: false
                    ) {
                        continuation.yield($0)
                    }
                }
                var stderr = Data()
                var waiting = false

                // 直到服务端钩子已经运行才中断，确认测试命中了传输中的操作。
                for await event in events {
                    if case .standardError(let data) = event { stderr.append(data) }
                    if String(decoding: stderr, as: UTF8.self).contains("SPOOKY_WAITING") {
                        waiting = true
                        if disconnect { try await remote.interruptMaster() } else { task.cancel() }
                        break
                    }
                }
                #expect(waiting)
                do {
                    _ = try await task.value
                    Issue.record("中断的推送不能报告成功")
                } catch {
                    #expect(
                        error is CancellationError || error is RemoteConnectionError
                            || ((error as? GitError)?.isCancelled ?? false)
                    )
                }
                _ = try await remote.reconnect()
                #expect(try await runner.status().branch.ahead == 1)
            }
            await remote.close()
            try await fixture.remove()
        } catch {
            await remote.close()
            try await fixture.remove()
            throw error
        }
    }

    /// 在服务器上执行交互式变基（reword、squash、过期计划、amend）与快照及远端配置撤销恢复。
    @Test("服务器交互式变基、过期计划与远端撤销恢复")
    func remoteRewriteAndUndo() async throws {
        let fixture = try await RemoteFixture.create()
        let remote = fixture.connection()

        do {
            let location = try await remote.open().location
            let runner = GitRunner(location: location, remote: remote)

            try await verifyRemoteRewriteAndUndo(
                in: location.path,
                root: fixture.root,
                runner: runner
            )

            await remote.close()
            try await fixture.remove()
        } catch {
            if let error = error as? GitError {
                Issue.record(Comment(rawValue: error.message))
            }

            await remote.close()
            try await fixture.remove()
            throw error
        }
    }
}

// MARK: - Helpers

extension RemoteHistorySyncTests {
    /// 初始化远端裸仓库与初始提交，完成交互式变基全链路并核对 `RepositoryUndo` 与远端配置撤销。
    private func verifyRemoteRewriteAndUndo(
        in repoPath: String,
        root: String,
        runner: GitRunner
    ) async throws {
        let files = RepositoryFiles(runner: runner)
        let working = WorkingCopyOperations(runner: runner)
        let remotes = RepositoryRemotes(runner: runner)
        let undo = RepositoryUndo(runner: runner)

        let bare = root + "/remote.git"
        _ = try await runner.run(["init", "--bare", bare])
        try await remotes.add(name: "origin", url: bare)

        for (name, subject) in [("你好 [*].txt", "一"), ("二.txt", "二"), ("三.txt", "三")] {
            try await files.write(Data((subject + "\n").utf8), to: repoPath + "/" + name)
            try await working.stageAll(staged: true)
            try await working.commit(subject: subject, body: "")
        }

        let initialSnapshot = try await undo.capture()

        // 执行服务器交互式变基各步（`reword`、`squash`、过期计划 `sequenceChanged` 与 `amend`）。
        try await verifyRemoteInteractiveRebase(in: repoPath, runner: runner)

        let rewrittenSnapshot = try await undo.capture()
        #expect(rewrittenSnapshot != initialSnapshot)

        // 核对远端快照撤销与重做恢复。
        try await undo.restore(initialSnapshot, expecting: rewrittenSnapshot, message: "remote undo")
        #expect(try await undo.capture() == initialSnapshot)

        try await undo.restore(rewrittenSnapshot, expecting: initialSnapshot, message: "remote redo")
        #expect(try await undo.capture() == rewrittenSnapshot)

        // 核对远端配置删除与撤销恢复。
        let record = try await remotes.removalRecord(of: ["origin"])
        try await remotes.remove("origin")
        #expect(try await remotes.configurations().isEmpty)

        try await remotes.undoRemove(record)
        #expect(try await remotes.configurations().map(\.name) == ["origin"])
    }

    /// 在远端工作区依次验证 `reword`（含特殊字符）、`squash`、过期计划拦截与 `amend` 旧提交。
    private func verifyRemoteInteractiveRebase(in repoPath: String, runner: GitRunner) async throws {
        let rewrite = RepositoryRewrite(runner: runner)
        let operations = WorkingCopyOperations(runner: runner)
        let files = RepositoryFiles(runner: runner)

        let initialCommits = try await reverseCommitIDs(in: runner)

        // 1. `reword` 根提交（Unicode、单引号、`$HOME`、反引号与 `#123` 行），验证 `rewrite-message` 原样保留。
        let specialMessage = "远端 'é' $HOME `x`\n\n#123 正文\n"
        let rewordPlan = try await rewrite.plan(.reword(initialCommits[0], message: specialMessage))
        try await rewrite.perform(rewordPlan)

        let rewordedID = try #require(try await rewrite.rewrittenCommit(of: rewordPlan))
        let storedMessage = try await rewrite.commits([rewordedID]).first?.message
        #expect(storedMessage?.trimmingCharacters(in: .newlines) == specialMessage.trimmingCharacters(in: .newlines))

        // 2. `squash` 合并最新两个提交并核对 `rewrittenCommit(of:)`。
        let afterReword = try await reverseCommitIDs(in: runner)
        let squashPlan = try await rewrite.plan(.squash([afterReword[2], afterReword[1]], into: nil))
        try await rewrite.perform(squashPlan)

        let squashedID = try #require(try await rewrite.rewrittenCommit(of: squashPlan))
        let squashedMessage = try await rewrite.commits([squashedID]).first?.message
        #expect(squashedMessage?.contains("三") ?? false)

        // 3. 过期计划触发 `spooky-remote.pl` 的 `rewrite-sequence` 失败并返回 `.sequenceChanged`。
        let afterSquash = try await reverseCommitIDs(in: runner)
        let dropPlan = try await rewrite.plan(.drop([afterSquash[1]]))
        let stalePlan = RewritePlan(
            action: dropPlan.action,
            head: dropPlan.head,
            base: dropPlan.base,
            onto: nil,
            commits: [],
            instructions: [],
            pushed: [],
            merged: []
        )

        let staleError = await #expect(throws: RewriteError.self) {
            try await rewrite.perform(stalePlan)
        }

        guard case .sequenceChanged(let result) = staleError else {
            Issue.record("服务器过期计划应当报告 .sequenceChanged")
            return
        }

        let stderr = result.map { String(decoding: $0.standardError, as: UTF8.self) } ?? ""
        #expect(stderr.contains("spooky-rewrite: commit sequence changed"))

        // 4. `amend` 停在旧提交并修补文件内容后继续完成。
        let amendPlan = try await rewrite.plan(.amend(afterSquash[0]))
        try await rewrite.perform(amendPlan)

        let pausedHead = try await rewrite.resolve("HEAD")
        #expect(pausedHead == afterSquash[0])
        #expect(try await operations.context(head: pausedHead).progress?.editedCommit == afterSquash[0])

        try await files.write(Data("远端修补\n".utf8), to: repoPath + "/你好 [*].txt")
        try await operations.stageAll(staged: true)
        try await operations.finish(.rebase, action: "continue")

        let amendedBytes = try await runner.run(["show", "HEAD~1:你好 [*].txt"])
        #expect(String(decoding: amendedBytes, as: UTF8.self) == "远端修补\n")
    }

    /// 按从旧到新顺序读取当前分支的全部提交哈希。
    private func reverseCommitIDs(in runner: GitRunner) async throws -> [String] {
        let output = try await runner.run(["rev-list", "--reverse", "HEAD"])
        return String(decoding: output, as: UTF8.self)
            .split(separator: "\n")
            .map(String.init)
    }
}
