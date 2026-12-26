import AppKit
import Foundation
import SpookyDomain
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Session

extension HistoryListTests {

    /// 读取引用期间又要求刷新时，读完后按最新的请求再读一次，读取开始之后新建的分支随之出现。
    @Test("读取引用期间的刷新在读完后补上")
    func refreshDuringReferenceRead() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        let tools = try FileViewsTests.temporaryDirectory()
        defer {
            try? FileManager.default.removeItem(at: directory)
            try? FileManager.default.removeItem(at: tools)
        }

        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)
        _ = try await runner.run(["commit", "--allow-empty", "-q", "-m", "first"])

        // 读全部引用的命令读完后停在闸门上，放行后才交出结果；其余命令直接交给 Git
        let gate = try ProcessGate(in: tools)
        defer { gate.release() }

        let gated = try Self.scriptedRunner(location: location, tools: tools, cases: """
            *for-each-ref*--sort=refname*)
                output=$(mktemp)
                /usr/bin/git "$@" > "$output"
                code=$?
                \(gate.command)
                cat "$output"
                rm -f "$output"
                exit $code
                ;;
            """)

        let status = try await runner.status()
        let history = RepositoryHistoryState()
        defer { history.close() }

        // 第一次读取读完引用后停在闸门上，这时新建分支并再要求刷新
        history.refresh(status: status, runner: gated)
        await gate.arrival()

        _ = try await runner.run(["branch", "late"])
        history.refresh(status: status, runner: gated)

        // 放行两次：第一次读取交出没有新分支的结果，读完时补上的刷新读到它
        gate.release()
        gate.release()
        await untilFinished { history.activeTasks }

        #expect(history.snapshot?.references.contains { $0.id == "refs/heads/late" } ?? false)
    }
}

// MARK: - HistoryListTests.LookupScene

extension HistoryListTests {
    /// 回到提交前后应保持不变的视图与历史状态。
    private struct LookupScene: Equatable {
        /// 当前主视图。
        let activeView: RepositoryView

        /// 是否显示整页详情。
        let showsCommitPage: Bool

        /// 历史只看的引用。
        let selectedReferences: Set<String>

        /// 搜索条件。
        let searchConditions: [HistorySearchCondition]

        /// 列表里已加载的提交。
        let commits: [HistoryCommit]

        /// 选中的提交。
        let selectedIDs: Set<String>

        /// 正在查找的提交。
        let lookup: String?

        /// 是否正在读取列表。
        let isLoading: Bool

        /// 记下会话此刻的状态。
        @MainActor
        init(_ session: RepositorySession) {
            activeView = session.activeView
            showsCommitPage = session.history.showsCommitPage
            selectedReferences = session.history.selectedReferences
            searchConditions = session.history.searchConditions
            commits = session.history.commits
            selectedIDs = session.history.selectedIDs
            lookup = session.history.lookup
            isLoading = session.history.isLoading
        }
    }

}

// MARK: - Fixture

extension HistoryListTests {
    /// 一个显示临时仓库的会话，按需带上它所在的窗口。
    struct SessionFixture {
        /// 仓库目录。
        let directory: URL

        /// 仓库的执行器。
        let runner: GitRunner

        /// 显示仓库的会话。
        let session: RepositorySession

        /// 会话所在的窗口；建立时没有要求则为 nil。
        let controller: RepositoryWindowController?

        /// 显示仓库之前另建的、没有引用指向的提交；建立时没有要求则为 nil。
        let orphan: HistoryCommit?

        /// 窗口的偏好域所在的临时目录；没有建窗口时为 nil。
        let defaultsDirectory: URL?

        /// 关闭会话与窗口，删除仓库与窗口的偏好域。
        @MainActor
        func close() {
            session.close()
            controller?.window?.close()
            try? FileManager.default.removeItem(at: directory)

            if let defaultsDirectory {
                try? FileManager.default.removeItem(at: defaultsDirectory)
            }
        }
    }

    /// 建立按顺序提交的仓库，每个提交改动 file.txt，再用会话显示它。
    ///
    /// 显示后再写入仓库，文件监听会引起自动刷新，重读历史时清掉找不到的说明。
    ///
    /// - Parameters:
    ///   - createsOrphan: 是否在显示仓库之前另建一个没有引用指向的提交，见 ``SessionFixture/orphan``。
    ///   - createsWindowController: 是否建出会话所在的窗口；副标题、远端变化后重读请求这类由窗口接上的行为才需要。
    ///   - prepare: 显示仓库之前对仓库的改动，参数是仓库的 runner 与目录；改动不会引起自动刷新。
    static func makeSession(
        commits: [String],
        createsOrphan: Bool = false,
        createsWindowController: Bool = false,
        prepare: (GitRunner, URL) async throws -> Void = { _, _ in }
    ) async throws -> SessionFixture {
        let directory = try FileViewsTests.temporaryDirectory()
        let location = RepositoryLocation.local(path: directory.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)
        try await importCommits(commits, with: runner)

        // 在文件监听开始之前写入，不会引起自动刷新
        let orphan = createsOrphan ? try await makeOrphan(with: runner) : nil
        try await prepare(runner, directory)

        // 列表里的头像不联网，全部显示首字母
        AvatarStore.shared.fetch = { _ in nil }

        let session = RepositorySession(
            makeRunner: { _ in runner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        var controller: RepositoryWindowController?
        var defaultsDirectory: URL?

        // 窗口要在显示仓库之前建好，与 App 里先有窗口、再在其中打开仓库的顺序相同
        if createsWindowController {
            let temporary = try temporaryDefaults()
            defaultsDirectory = temporary.directory

            controller = RepositoryWindowController(
                coordinator: SpookyApplicationController(
                    bookmarks: RepositoryBookmarks(defaults: temporary.defaults),
                    recentDocuments: .ignoring,
                    fileWatcher: NoopFileWatcher()
                ),
                session: session
            )
        }

        session.display(location)
        session.refresh(full: true)
        await session.waitForRefresh()

        // 刷新带起的引用、第一页与提交数也都读完，测试从读好的历史开始
        await untilFinished { session.history.activeTasks }

        return SessionFixture(
            directory: directory,
            runner: runner,
            session: session,
            controller: controller,
            orphan: orphan,
            defaultsDirectory: defaultsDirectory
        )
    }

    /// 在空仓库的 main 上按顺序写入提交，每个提交改动 file.txt，提交人日期逐个递增。
    static func importCommits(_ messages: [String], with runner: GitRunner) async throws {
        // 一次 fast-import 写入全部提交
        var stream = ""

        for (index, message) in messages.enumerated() {
            let content = "\(index)\n"
            stream += "commit refs/heads/main\nmark :\(index + 1)\n"
            stream += "committer Spooky Test <spooky@example.invalid> \(1_700_000_000 + index * 60) +0000\n"
            stream += "data \(message.utf8.count)\n\(message)\n"
            stream += index == 0 ? "" : "from :\(index)\n"
            stream += "M 100644 inline file.txt\ndata \(content.utf8.count)\n\(content)\n"
        }

        _ = try await runner.run(["fast-import", "--quiet"], input: Data(stream.utf8))
        _ = try await runner.run(["reset", "-q", "--hard"])
    }

    /// 从 HEAD 沿历史往回数的第 `offset` 个提交，HEAD 是第 0 个。
    static func commit(at offset: Int, with runner: GitRunner) async throws -> HistoryCommit {
        let head = try await RepositoryReferences(runner: runner).resolve("HEAD")
        let page = try await RepositoryHistory(runner: runner).page(
            roots: [head],
            offset: offset,
            limit: 1
        )

        return try #require(page.commits.first)
    }

    /// 经脚本执行 Git 的执行器：脚本按 `cases` 处理匹配的命令，其余命令直接交给 Git；
    /// 与临时仓库一样忽略系统和用户的全局配置。
    ///
    /// - Parameters:
    ///   - location: 仓库位置。
    ///   - tools: 放脚本的临时目录，由调用方删除。
    ///   - cases: 按命令参数匹配的 `case` 分支，每个分支自行以 `;;` 结束。
    static func scriptedRunner(location: RepositoryLocation, tools: URL, cases: String) throws -> GitRunner {
        let script = tools.appending(path: "scripted-git")

        try Data("""
            #!/bin/sh
            case "$*" in
            \(cases)
            esac
            exec /usr/bin/git "$@"
            """.utf8).write(to: script)

        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: script.path)

        return GitRunner(
            location: location,
            executablePath: script.path,
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": "/dev/null",
                "GIT_CONFIG_SYSTEM": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
            ])
        )
    }

    /// 用 HEAD 的树另建一个没有引用指向的提交，它不在仓库的任何历史里。
    private static func makeOrphan(with runner: GitRunner) async throws -> HistoryCommit {
        let tree = try await runner.run(["rev-parse", "HEAD^{tree}"])

        // commit-tree 只写入提交对象，不移动任何引用
        let dangling = try await runner.run([
            "commit-tree",
            String(decoding: tree, as: UTF8.self).trimmingCharacters(in: .newlines),
            "-m",
            "dangling",
        ])
        let id = String(decoding: dangling, as: UTF8.self).trimmingCharacters(in: .newlines)

        // 以它为根的第一条记录就是它自己
        let page = try await RepositoryHistory(runner: runner).page(roots: [id], limit: 1)

        return try #require(page.commits.first)
    }
}
