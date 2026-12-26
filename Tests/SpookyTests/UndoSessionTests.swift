import AppKit
import Foundation
import SpookyDomain
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - UndoSessionTests

/// 按仓库的撤销与重做：写操作的登记、菜单的标题与不可用原因、窗口的撤销对象，以及经写队列的执行。
@MainActor
struct UndoSessionTests {
    /// 提交、丢弃与删除操作均可撤销与重做，并按操作类型恢复工作区、暂存区、储藏与分支。
    @Test("提交、丢弃与删除操作的撤销与重做")
    func sessionRoundTrips() async throws {
        let fixture = try await Fixture()
        defer { fixture.remove() }

        try await verifyDiscardedChangesRoundTrip(in: fixture)
        try await verifyCommitRoundTrip(in: fixture)
        try await verifyDeletionsRoundTrip(in: fixture)
    }

    /// 不可逆操作清空撤销栈；外部变更、写操作进行中、冲突与自动获取均按规则阻塞或让路于撤销。
    @Test("不可逆、外部变更、忙碌与后台自动获取的撤销阻塞规则")
    func blockingAndBackgroundRules() async throws {
        let fixture = try await Fixture()
        defer { fixture.remove() }

        try await verifyIrreversibleOperations(in: fixture)
        try await verifyChangedRepository(in: fixture)
        try await verifyUndoDuringBackgroundWrite(in: fixture)
        try await verifyBusy(in: fixture)
    }

    /// 同一仓库在多个窗口间共用撤销栈；窗口将 Edit 菜单的撤销交由仓库撤销管理器并在输入文字时切换。
    @Test("多窗口共享撤销栈与窗口撤销管理器菜单标题")
    func sharedHistoryAndWindowUndoManager() async throws {
        let fixture = try await Fixture()
        defer { fixture.remove() }

        try await verifySharedHistory(in: fixture)
        try await verifyWindowUndoManager(in: fixture)
    }
}

// MARK: - Steps

extension UndoSessionTests {
    /// 丢掉本地改动的操作都可以撤销，误丢的改动能找回：丢弃所选的行、把文件恢复到某个版本、Revert to Revision 与硬重置
    /// 撤销后改动回来，丢弃行的重做再丢弃一次。
    private func verifyDiscardedChangesRoundTrip(in fixture: Fixture) async throws {
        let session = fixture.session
        let root = try await fixture.head()
        session.onConfirm = { $0.action() }

        // 丢弃所选的行：撤销后文件回到丢弃前，重做再丢弃一次
        try fixture.write("base\nadded\n")
        await fixture.refresh()
        try await Self.discardFirstChangedLine(in: fixture)
        #expect(try fixture.read() == "base\n")

        try await fixture.perform { session.undoLastOperation() }
        #expect(try fixture.read() == "base\nadded\n")

        try await fixture.perform { session.redoLastOperation() }
        #expect(try fixture.read() == "base\n")

        // Restore…、Revert to Revision… 与硬重置各自丢掉改动，撤销后改动回来
        try fixture.write("changed\n")
        await fixture.refresh()

        let operations: [() -> Void] = [
            { session.restoreFile("a b.txt", at: root) },
            { session.revert(session.status?.entries ?? [], to: root) },
            { session.reset(to: root, mode: .hard) },
        ]

        for operation in operations {
            try await fixture.perform(operation)
            #expect(try fixture.read() == "base\n")

            try await fixture.perform { session.undoLastOperation() }
            #expect(try fixture.read() == "changed\n")
        }
    }

    /// 提交可以撤销：撤销后提交前暂存的改动回到暂存区，重做后提交回来；菜单标题由撤销管理器生成。
    private func verifyCommitRoundTrip(in fixture: Fixture) async throws {
        let session = fixture.session
        let root = try await fixture.head()
        let stage = OperationDescriptor.workingCopy(.stage)
        let commit = OperationDescriptor.workingCopy(.commit)

        try fixture.write("changed\n")
        await fixture.refresh()
        try await fixture.perform { session.stageAll(staged: true) }

        try await fixture.perform {
            session.confirmCommit(("提交 [x]", ""), amend: false, signOff: false, skipHooks: false)
        }

        let committed = try await fixture.head()
        #expect(committed != root)
        #expect(try await Self.settledState(of: session, redo: false) == .available(commit))

        // 撤销提交：HEAD 回到原处，改动回到暂存区，下一项是暂存
        try await fixture.perform { session.undoLastOperation() }

        #expect(try await fixture.head() == root)
        #expect(session.status?.entries.first?.staged == .modified)
        #expect(try await Self.settledState(of: session, redo: false) == .available(stage))
        #expect(try await Self.settledState(of: session, redo: true) == .available(commit))

        // 重做：提交回来，没有可重做的操作
        try await fixture.perform { session.redoLastOperation() }

        #expect(try await fixture.head() == committed)
        #expect(try await Self.settledState(of: session, redo: true) == .empty)

        // 撤销与重做记进 Activity，名称由撤销管理器生成
        let titles = session.activities.items
            .filter { $0.repository == fixture.location }
            .map(\.title)

        #expect(titles.contains(UndoManager().undoMenuTitle(forUndoActionName: AppLocalization.text("working.commit"))))
    }

    /// 删除储藏与强制删除没合并的分支都可以撤销：撤销后储藏与分支都回来，里面的改动与提交还在。
    private func verifyDeletionsRoundTrip(in fixture: Fixture) async throws {
        let session = fixture.session
        session.onConfirm = { $0.action() }

        // 储藏一份改动后删掉这个储藏
        try fixture.write("stashed\n")
        _ = try await fixture.runner.run(["stash", "push", "-q", "-m", "储藏 [x]"])
        await fixture.refresh()

        let stash = try #require(session.stashes.entries.first)
        try await fixture.perform { session.deleteStashes([stash]) }
        #expect(session.stashes.entries.isEmpty)

        try await fixture.perform { session.undoLastOperation() }
        #expect(session.stashes.entries.map(\.id) == [stash.id])

        // 分支上有 main 没有的提交，强制删除
        _ = try await fixture.runner.run(["switch", "-q", "-c", "topic"])
        try fixture.write("topic\n")
        _ = try await fixture.runner.run(["commit", "-q", "-am", "topic"])
        _ = try await fixture.runner.run(["switch", "-q", "main"])
        await fixture.refresh()

        try await fixture.perform {
            session.deleteBranches(["refs/heads/topic"], force: true, deletingUpstream: false)
        }

        #expect(!Self.hasBranch("topic", in: session))

        try await fixture.perform { session.undoLastOperation() }
        #expect(Self.hasBranch("topic", in: session))
    }

    /// 不能撤销的写操作清空撤销栈，菜单写明上一个操作不能撤销：没有声明的写操作与准备反向操作失败的写操作都这样处理；
    /// 自动获取这类不登记的操作不改动撤销栈。
    private func verifyIrreversibleOperations(in fixture: Fixture) async throws {
        let session = fixture.session

        // 不登记的操作不改动撤销栈
        try await fixture.createBranch("topic")

        try await fixture.perform {
            session.performGit({ _, _ in }, operation: .custom("Background"), undo: .unrecorded)
        }

        #expect(try await Self.settledState(of: session, redo: false) == .available(.custom("Branch")))

        // 没有声明的写操作按不能撤销处理
        try await fixture.perform {
            session.performGit(
                { runner, _ in _ = try await runner.run(["config", "--local", "x.y", "z"]) },
                operation: .custom("Push")
            )
        }

        #expect(try await Self.settledState(of: session, redo: false) == .irreversible(.custom("Push")))
        #expect(session.undoHistory?.undoEntries.isEmpty ?? false)

        // 准备反向操作失败时操作照常执行，同样按不能撤销处理
        try await fixture.createBranch("other")

        try await fixture.perform {
            session.performGit(
                { runner, _ in _ = try await runner.run(["config", "--local", "x.y", "w"]) },
                operation: .custom("Prepare"),
                undo: .inverse { _ in throw RepositoryReadError.invalidQuery }
            )
        }

        #expect(try await Self.settledState(of: session, redo: false) == .irreversible(.custom("Prepare")))
        #expect(session.undoHistory?.undoEntries.isEmpty ?? false)
    }

    /// 操作之后仓库在外部又被改动：菜单写明仓库已变化；看起来没变、内容却变了时，执行前的完整核对拒绝并说明原因。
    private func verifyChangedRepository(in fixture: Fixture) async throws {
        let session = fixture.session
        let stage = OperationDescriptor.workingCopy(.stage)
        var failures: [CoreFailure] = []
        session.onFailure = { failures.append($0) }

        try fixture.write("changed\n")
        await fixture.refresh()
        try await fixture.perform { session.stageAll(staged: true) }
        #expect(try await Self.settledState(of: session, redo: false) == .available(stage))

        // 外部新建分支：界面的引用快照与记录不同
        _ = try await fixture.runner.run(["branch", "outside"])
        await fixture.refresh()

        #expect(Self.hasBranch("outside", in: session))

        #expect(
            try await Self.settledState(of: session, redo: false)
                == .blocked(stage, reason: .changed)
        )

        // 删掉外部分支后又一致
        _ = try await fixture.runner.run(["branch", "-D", "outside"])
        await fixture.refresh()
        #expect(try await Self.settledState(of: session, redo: false) == .available(stage))

        // 文件带着未暂存的改动时新建分支，之后再改一次这个文件：文件状态不变，只有完整核对能发现
        try fixture.write("changed twice\n")
        await fixture.refresh()
        try await fixture.createBranch("changedTopic")

        try fixture.write("changed three times\n")
        await fixture.refresh()
        #expect(try await Self.settledState(of: session, redo: false) == .available(.custom("Branch")))

        try await fixture.perform { session.undoLastOperation() }

        #expect(failures.last.map(FailureLocalizer.localize)?.title == AppLocalization.text("undo.error.changed"))
        #expect(session.undoHistory?.undoEntries.count == 2)
        #expect(try fixture.read() == "changed three times\n")
    }

    /// 自动获取执行期间撤销菜单可用；撤销排进来后菜单不可用，自动获取停下，记录写明让给了撤销、记为取消，撤销随后执行。
    private func verifyUndoDuringBackgroundWrite(in fixture: Fixture) async throws {
        let session = fixture.session
        try await fixture.createBranch("backgroundTopic")

        // 后台写操作一直执行到被取消
        let (held, continuation) = AsyncStream<Void>.makeStream()
        defer { continuation.finish() }

        let title = AppLocalization.text("sync.autoFetch")

        let accepted = session.performGit(
            { _, _ in
                for await _ in held { }
                try Task.checkCancellation()
            },
            operation: .sync(.autoFetch),
            background: true,
            touchesWorkingCopy: false,
            undo: .unrecorded
        )

        // 撤销不可用时后面的撤销不会开始，这里就停下
        #expect(accepted)
        try #require(session.undoMenuState(redo: false) == .available(.custom("Branch")))

        // 撤销排在执行中的自动获取后面，排着的时候不能再撤销
        session.undoLastOperation()
        #expect(session.undoMenuState(redo: false) == .blocked(.custom("Branch"), reason: .busy))

        await until { session.engine.writeQueue.isIdle(fixture.location) }
        await fixture.refresh()

        // 自动获取记为取消并写明让给了撤销；撤销删掉了分支
        let record = session.activities.items.first {
            $0.repository == fixture.location && $0.title == title
        }

        let undo = UndoManager().undoMenuTitle(forUndoActionName: "Branch")

        #expect(record?.status == .cancelled)
        #expect(record?.log.contains(AppLocalization.text("sync.autoFetch.yielded", undo)) ?? false)
        #expect(!Self.hasBranch("backgroundTopic", in: session))
    }

    /// 写操作进行中与合并停在冲突上时都不能撤销，原因写明有正在进行的操作。
    private func verifyBusy(in fixture: Fixture) async throws {
        let session = fixture.session
        let runner = fixture.runner

        try await fixture.createBranch("busyTopic")

        // 写操作期间：写任务在主线程上执行，发起后让出主线程之前它还没有结束
        session.performGit({ _, _ in }, operation: .custom("Wait"), undo: .unrecorded)
        #expect(session.undoMenuState(redo: false) == .blocked(.custom("Branch"), reason: .busy))

        await session.writeTask?.value
        await session.waitForRefresh()

        // 合并停在冲突上
        _ = try await runner.run(["switch", "-q", "busyTopic"])
        try fixture.write("topic\n")
        _ = try await runner.run(["commit", "-q", "-a", "-m", "topic"])
        _ = try await runner.run(["switch", "-q", "main"])
        try fixture.write("main\n")
        _ = try await runner.run(["commit", "-q", "-a", "-m", "main"])
        _ = try await runner.execute(["merge", "-q", "busyTopic"], acceptedExitCodes: [0, 1])

        // 进行中的操作由会话在刷新后另行读取，读到合并就是读完
        await fixture.refresh()
        await until { session.context?.operation == .merge }

        #expect(session.undoMenuState(redo: false) == .blocked(.custom("Branch"), reason: .busy))
    }

    /// 同一仓库开在两个窗口里共用撤销栈：在一个窗口里做的操作可以在另一个窗口里撤销。
    private func verifySharedHistory(in fixture: Fixture) async throws {
        let other = RepositorySession(
            makeRunner: { [runner = fixture.runner] _ in runner },
            engine: fixture.session.engine
        )
        defer { other.close() }

        other.display(fixture.location)
        try await fixture.createBranch("topic")

        // 另一个会话读完引用后，菜单与撤销栈都与第一个会话相同
        other.refresh(full: true)
        await other.waitForRefresh()
        await untilFinished { other.history.activeTasks + other.stashes.activeTasks }

        #expect(Self.hasBranch("topic", in: other))
        #expect(other.undoHistory === fixture.session.undoHistory)
        #expect(try await Self.settledState(of: other, redo: false) == .available(.custom("Branch")))

        // 在另一个会话里撤销，分支被删掉
        other.undoLastOperation()
        await other.writeTask?.value

        let lookup = try await fixture.runner.execute(
            ["rev-parse", "-q", "--verify", "refs/heads/topic"],
            acceptedExitCodes: [1]
        )

        #expect(lookup.exitCode == 1)
    }

    /// 窗口把 Edit 菜单的撤销交给仓库的撤销管理器：标题是 “Undo <操作名>”，编辑文字时换成文字的撤销。
    private func verifyWindowUndoManager(in fixture: Fixture) async throws {
        let suite = fixture.directory.appending(path: "defaults").path
        let defaults = try #require(UserDefaults(suiteName: suite))

        let controller = RepositoryWindowController(
            coordinator: SpookyApplicationController(
                bookmarks: RepositoryBookmarks(defaults: defaults),
                recentDocuments: .ignoring,
                fileWatcher: NoopFileWatcher()
            ),
            session: fixture.session
        )
        defer { controller.window?.close() }

        controller.display(fixture.location)
        await fixture.session.waitForRefresh()

        let window = try #require(controller.window)
        let item = NSMenuItem(title: "Undo", action: Selector(("undo:")), keyEquivalent: "z")

        #expect(window.undoManager === controller.repositoryUndoManager)
        #expect(!window.validateUserInterfaceItem(item))

        // 可以撤销的操作：菜单项可用，标题带操作名
        try await fixture.createBranch("windowTopic")
        _ = try await Self.settledState(of: fixture.session, redo: false)

        #expect(window.validateUserInterfaceItem(item))
        #expect(item.title == UndoManager().undoMenuTitle(forUndoActionName: "Branch"))

        // 不能撤销的操作：菜单项不可用，标题写明原因
        fixture.session.undoHistory?.recordIrreversible(.custom("Push"))

        #expect(!window.validateUserInterfaceItem(item))
        #expect(item.title == AppLocalization.text("undo.cannotUndo", "Push"))

        // 文字的撤销与仓库的撤销分开
        let field = NSTextField()
        window.contentView?.addSubview(field)
        window.makeFirstResponder(field)

        #expect(window.undoManager === controller.textUndoManager)
    }
}

// MARK: - Helpers

extension UndoSessionTests {
    /// 等会话不再忙于写入或刷新，再读菜单状态；本机仓库的文件监听随时可能触发一次刷新。
    static func settledState(of session: RepositorySession, redo: Bool) async throws -> UndoMenuState {
        await until {
            guard case .blocked(_, reason: .busy) = session.undoMenuState(redo: redo) else {
                return true
            }

            return false
        }

        return session.undoMenuState(redo: redo)
    }

    /// 会话的引用快照里是否已有这个本地分支。
    static func hasBranch(_ name: String, in session: RepositorySession) -> Bool {
        session.history.snapshot?.references.contains { $0.id == "refs/heads/" + name } ?? false
    }

    /// 选中仓库里唯一的文件，等工作区一侧的 Diff 读完，再丢弃第一行改动。
    private static func discardFirstChangedLine(in fixture: Fixture) async throws {
        let session = fixture.session
        let entry = try #require(session.status?.entries.first)
        let row = StatusRowID(path: entry.path, kind: entry.kind)

        // 选中后会话同步开始读 Diff，读完时清除读取中的标记
        session.selectedID = row
        session.selectedIDs = [row]
        await until { !session.isLoadingDiff }

        let file = try #require(session.diffSnapshot?.diff?.files.first)
        let hunk = try #require(file.hunks.first)
        let line = try #require(hunk.lines.first { $0.isChange })

        try await fixture.perform {
            session.apply(file: file.id, hunk: hunk.id, lines: [line.id], discard: true)
        }
    }
}

// MARK: UndoSessionTests.Fixture

extension UndoSessionTests {
    /// 一个提交过一次的临时仓库，以及显示它的会话。
    @MainActor
    struct Fixture {
        /// 仓库目录，路径带空格与中文。
        let directory: URL

        /// 仓库位置。
        let location: RepositoryLocation

        /// 忽略用户配置的执行器。
        let runner: GitRunner

        /// 显示仓库的会话。
        let session: RepositorySession

        /// 建好仓库并读取一次完整状态。
        ///
        /// - Parameter allowsFileSubmodules: 允许子模块经 file 协议克隆本机路径。
        init(allowsFileSubmodules: Bool = false) async throws {
            directory = FileManager.default.temporaryDirectory
                .appending(path: "spooky-undo 撤销-" + UUID().uuidString)

            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
            location = RepositoryLocation.local(path: directory.path)

            runner = try await FileViewsTests.initializeRepository(
                at: location,
                allowsFileSubmodules: allowsFileSubmodules
            )

            try Data("base\n".utf8).write(to: directory.appending(path: "a b.txt"))
            _ = try await runner.run(["add", "--all"])
            _ = try await runner.run(["commit", "-q", "-m", "root"])

            let runner = runner
            session = RepositorySession(
                makeRunner: { _ in runner },
                engine: SpookyEngine(fileWatcher: NoopFileWatcher())
            )

            session.display(location)
            session.refresh(full: true)
            await session.waitForRefresh()
        }

        /// 发起写操作，等它与随后的完整刷新、引用读取都结束。
        func perform(_ start: () -> Void) async throws {
            start()

            await session.writeTask?.value
            await session.waitForRefresh()
            await waitForReads()
        }

        /// 经会话的写队列新建分支，声明为可撤销，操作名为 “Branch”。
        func createBranch(_ name: String) async throws {
            try await perform {
                session.performGit(
                    { runner, _ in _ = try await runner.run(["branch", name]) },
                    operation: .custom("Branch"),
                    undo: .reversible
                )
            }
        }

        /// 读取一次完整状态，等引用与储藏也读完。
        func refresh() async {
            session.refresh(full: true)

            await session.waitForRefresh()
            await waitForReads()
        }

        /// 改写仓库里唯一的文件。
        func write(_ content: String) throws {
            try Data(content.utf8).write(to: directory.appending(path: "a b.txt"))
        }

        /// 读出仓库里唯一的文件。
        func read() throws -> String {
            try String(contentsOf: directory.appending(path: "a b.txt"), encoding: .utf8)
        }

        /// HEAD 所在的提交。
        func head() async throws -> String {
            try await RepositoryReferences(runner: runner).resolve("HEAD")
        }

        /// 经脚本执行 Git 的执行器：闸门武装后，第一条带 `subcommands` 所列参数的命令认领武装并停在闸门上，
        /// 放行后再执行；其余命令直接交给系统 Git。
        ///
        /// - Parameters:
        ///   - subcommands: 要拦下的 Git 子命令，写成 shell `case` 的模式，如 `merge|push`，逐个参数比较。
        ///   - gate: 认领后停住的闸门。
        ///   - claimed: 认领后、停住前执行的一行 shell，如往标准错误写一行进度。
        func gatedRunner(intercepting subcommands: String, gate: ProcessGate, claimed: String = ":") throws -> GitRunner {
            let root = directory.appending(path: ".git")
            let script = root.appending(path: "gated-git")
            let source = """
                #!/bin/sh
                set -eu
                for arg in "$@"; do
                    case "$arg" in
                        \(subcommands))
                            if \(gate.claim); then
                                \(claimed)
                                \(gate.hold)
                                break
                            fi
                            ;;
                    esac
                done
                exec /usr/bin/git "$@"

                """

            try Data(source.utf8).write(to: script)
            try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)

            return GitRunner(
                location: location,
                executablePath: script.path,
                environment: .inherit.updating([
                    "GIT_CONFIG_GLOBAL": "/dev/null",
                    "GIT_CONFIG_SYSTEM": "/dev/null",
                    "GIT_CONFIG_NOSYSTEM": "1",
                    "GIT_CONFIG_PARAMETERS": nil,
                    "GIT_CONFIG_COUNT": nil,
                ])
            )
        }

        /// 关闭会话并删除临时仓库。
        func remove() {
            session.close()
            try? FileManager.default.removeItem(at: directory)
        }

        /// 等引用与储藏的读取结束；读取期间又要求的刷新在读完后另起任务，也一起等完。
        private func waitForReads() async {
            await untilFinished { session.history.activeTasks + session.stashes.activeTasks }
        }
    }
}
