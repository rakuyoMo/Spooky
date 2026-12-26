import Foundation
import SpookyDomain
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - WorktreeSessionTests

/// 核对工作树删除与可选本地分支删除的先后关系、失败边界与陈旧选择保护。
@MainActor
struct WorktreeSessionTests {
    /// 默认只删除工作树；勾选本地分支时按安全删除顺序同时删除工作树分支。
    @Test("删除工作树与关联本地分支")
    func removesWorktreeAndOptionalBranch() async throws {
        let fixture = try await WorktreeSessionFixture.make()
        defer {
            fixture.session.close()
            try? FileManager.default.removeItem(at: fixture.root)
        }

        let keptPath = try await fixture.addWorktree(named: "kept")
        let kept = try #require(await fixture.waitForWorktree(at: keptPath, branch: "kept"))

        #expect(fixture.session.removeWorktree(kept, force: false))
        await fixture.settle()

        #expect(try await fixture.hasBranch("kept"))
        #expect(try await !fixture.hasWorktree(at: keptPath))

        let removedPath = try await fixture.addWorktree(named: "removed")
        let removed = try #require(await fixture.waitForWorktree(at: removedPath, branch: "removed"))

        #expect(
            fixture.session.removeWorktree(
                removed,
                force: false,
                deletingBranch: "refs/heads/removed"
            )
        )
        await fixture.settle()

        #expect(try await !fixture.hasBranch("removed"))
        #expect(try await !fixture.hasWorktree(at: removedPath))
    }

    /// 第一步失败时保留分支，第二步失败时保留已删除的工作树并报告错误。
    @Test("工作树删除的两步失败边界")
    func keepsBranchWhenEitherStepCannotComplete() async throws {
        let fixture = try await WorktreeSessionFixture.make()
        defer {
            fixture.session.close()
            try? FileManager.default.removeItem(at: fixture.root)
        }

        var failures: [CoreFailure] = []
        fixture.session.onFailure = { failures.append($0) }

        let dirtyPath = try await fixture.addWorktree(named: "dirty")
        try Data("uncommitted\n".utf8).write(to: URL(filePath: dirtyPath).appending(path: "dirty.txt"))
        let dirty = try #require(await fixture.waitForWorktree(at: dirtyPath, branch: "dirty"))

        #expect(
            fixture.session.removeWorktree(
                dirty,
                force: false,
                deletingBranch: "refs/heads/dirty"
            )
        )
        await fixture.settle()

        #expect(!failures.isEmpty)
        #expect(try await fixture.hasBranch("dirty"))
        #expect(try await fixture.hasWorktree(at: dirtyPath))

        failures.removeAll()
        let unmergedPath = try await fixture.addWorktree(named: "unmerged")
        try Data("committed\n".utf8).write(to: URL(filePath: unmergedPath).appending(path: "commit.txt"))
        _ = try await fixture.runner.run(["-C", unmergedPath, "add", "commit.txt"])
        _ = try await fixture.runner.run(["-C", unmergedPath, "commit", "-q", "-m", "unmerged"])
        let unmerged = try #require(await fixture.waitForWorktree(at: unmergedPath, branch: "unmerged"))

        #expect(
            fixture.session.removeWorktree(
                unmerged,
                force: false,
                deletingBranch: "refs/heads/unmerged"
            )
        )
        await fixture.settle()

        #expect(!failures.isEmpty)
        #expect(try await !fixture.hasWorktree(at: unmergedPath))
        #expect(try await fixture.hasBranch("unmerged"))
    }

    /// 工作树被外部替换后，旧快照不能删除新工作树或同名分支。
    @Test("陈旧工作树选择不会误删分支")
    func rejectsStaleWorktreeSelection() async throws {
        let fixture = try await WorktreeSessionFixture.make()
        defer {
            fixture.session.close()
            try? FileManager.default.removeItem(at: fixture.root)
        }

        let path = try await fixture.addWorktree(named: "old")
        let old = try #require(await fixture.waitForWorktree(at: path, branch: "old"))

        try await RepositoryWorktrees(runner: fixture.runner).remove(old, force: false)
        _ = try await fixture.runner.run(["branch", "new"])
        _ = try await fixture.runner.run(["worktree", "add", "-q", path, "new"])

        #expect(
            fixture.session.removeWorktree(
                old,
                force: false,
                deletingBranch: "refs/heads/old"
            )
        )
        await fixture.settle()

        #expect(try await fixture.hasBranch("old"))
        #expect(try await fixture.hasBranch("new"))
        #expect(try await fixture.hasWorktree(at: path))
    }
}

// MARK: - WorktreeSessionFixture

/// 为工作树会话测试创建隔离仓库，并提供不依赖时序的状态等待。
@MainActor
private struct WorktreeSessionFixture {
    /// 测试临时目录。
    let root: URL

    /// 测试仓库目录。
    let repository: URL

    /// 隔离配置的 Git 执行器。
    let runner: GitRunner

    /// 连接测试仓库的会话。
    let session: RepositorySession

    /// 解析临时目录经过的符号链接，统一与 Git 返回的工作树路径比较。
    private static func resolved(_ path: String) -> String {
        URL(fileURLWithPath: path).resolvingSymlinksInPath().path
    }

    /// 创建带初始提交的测试仓库与会话。
    static func make() async throws -> Self {
        let root = try FileViewsTests.temporaryDirectory().resolvingSymlinksInPath()
        let repository = root.appending(path: "repository")
        try FileManager.default.createDirectory(at: repository, withIntermediateDirectories: false)

        let location = RepositoryLocation.local(path: repository.path)
        let runner = try await FileViewsTests.initializeRepository(at: location)
        _ = try await runner.run(["commit", "--allow-empty", "-q", "-m", "root"])

        let session = RepositorySession(
            makeRunner: { _ in runner },
            engine: SpookyEngine(fileWatcher: NoopFileWatcher())
        )
        session.display(location)
        session.refresh(full: true)
        await session.waitForRefresh()

        return Self(root: root, repository: repository, runner: runner, session: session)
    }

    /// 新建本地分支与工作树，返回工作树路径。
    func addWorktree(named branch: String) async throws -> String {
        _ = try await runner.run(["branch", branch])

        let path = root.appending(path: branch).path
        _ = try await runner.run(["worktree", "add", "-q", path, branch])

        let listed = try await RepositoryWorktrees(runner: runner).list()
        #expect(
            listed.contains {
                Self.resolved($0.path) == Self.resolved(path)
                    && $0.branch == "refs/heads/" + branch
            }
        )

        session.worktrees.suspend()
        session.refresh(full: true)
        await session.waitForRefresh()
        await reloadWorktrees(in: session, runner: runner, expecting: (path, branch))
        return path
    }

    /// 等写入与会话完整刷新结束。
    func settle() async {
        await session.writeTask?.value
        await session.waitForRefresh()
    }

    /// 等待指定路径的工作树出现在最新清单中。
    func waitForWorktree(at path: String, branch: String) async -> Worktree? {
        await until {
            session.worktrees.items.contains {
                Self.resolved($0.path) == Self.resolved(path)
                    && $0.branch == "refs/heads/" + branch
            }
        }

        return session.worktrees.items.first { Self.resolved($0.path) == Self.resolved(path) }
    }

    /// 取消完整刷新带起的工作树读取，再按测试目标直接读取最新清单。
    func reloadWorktrees(
        in session: RepositorySession,
        runner: GitRunner,
        expecting: (path: String, branch: String)
    ) async {
        session.worktrees.suspend()
        session.worktrees.refresh(runner: runner, records: false)
        await session.worktrees.waitForRefresh()

        #expect(
            session.worktrees.items.contains {
                Self.resolved($0.path) == Self.resolved(expecting.path)
                    && $0.branch == "refs/heads/" + expecting.branch
            }
        )
    }

    /// 查询分支是否仍存在。
    func hasBranch(_ branch: String) async throws -> Bool {
        let output = try await runner.run(["for-each-ref", "--format=%(refname)", "refs/heads/" + branch])
        return !output.isEmpty
    }

    /// 查询工作树是否仍登记在仓库中。
    func hasWorktree(at path: String) async throws -> Bool {
        let output = try await runner.run(["worktree", "list", "--porcelain"])
        let expected = Self.resolved(path)

        return String(decoding: output, as: UTF8.self)
            .split(separator: "\n")
            .compactMap { $0.split(separator: " ", maxSplits: 1).last }
            .contains { Self.resolved(String($0)) == expected }
    }
}
