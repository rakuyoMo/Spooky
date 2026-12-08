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

    /// 同一仓库开在两个窗口里共用撤销栈：在一个窗口里做的操作可以在另一个窗口里撤销。
    @Test("两个窗口共用撤销栈")
    func sharedHistory() async throws {
        let fixture = try await Fixture()
        defer { fixture.remove() }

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
    @Test("窗口的撤销对象与菜单标题")
    func windowUndoManager() async throws {
        let fixture = try await Fixture()
        defer { fixture.remove() }

        let suite = fixture.directory.appending(path: "defaults").path
        let defaults = try #require(UserDefaults(suiteName: suite))

        let controller = RepositoryWindowController(
            coordinator: SpookyApplicationController(
                bookmarks: RepositoryBookmarks(defaults: defaults),
                recentDocuments: .ignoring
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
        try await fixture.createBranch("topic")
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
            session = RepositorySession(makeRunner: { _ in runner })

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
