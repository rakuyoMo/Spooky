import Foundation
import Testing
import TestSupport

@testable import SpookyMacAdapters

// MARK: - RepositoryWorktreesTests

/// 核对工作树修复条件通过 Swift 桥接为可供界面显示的错误。
struct RepositoryWorktreesTests {
    /// 修复前核对的各项失败映射为对应 Swift 错误，目录有效时正常返回。
    @Test("修复前核对选中的目录")
    func repairValidation() async throws {
        let temporary = try TemporaryRepository()
        let otherTemporary = try TemporaryRepository()

        defer {
            temporary.remove()
            otherTemporary.remove()
        }

        let repository = try await WorktreeRepository(temporary)
        let worktrees = RepositoryWorktrees(runner: repository.runner)

        // live 留在原处，原处移到新处后失效。
        try await worktrees.add(at: repository.sibling("live"), revision: "feature", detach: false, force: false)
        try await worktrees.add(at: repository.sibling("原处"), revision: "HEAD", detach: true, force: false)
        try FileManager.default.moveItem(atPath: repository.sibling("原处"), toPath: repository.sibling("新处"))
        try FileManager.default.createDirectory(atPath: repository.sibling("空"), withIntermediateDirectories: false)

        let listed = try await worktrees.list()
        let live = try #require(listed.first { $0.path.hasSuffix("/live") })
        let moved = try #require(listed.first { $0.path.hasSuffix("/原处") })

        // 另一个仓库和它的工作树分别提供读不了的 Git 文件与指向外部的 Git 登记。
        let other = try await WorktreeRepository(otherTemporary)
        try await RepositoryWorktrees(runner: other.runner)
            .add(at: other.sibling("外人"), revision: "feature", detach: false, force: false)

        let problem = { (worktree: Worktree, directory: String) async throws -> WorktreeRepairProblem? in
            do {
                try await worktrees.validateRepair(of: worktree, at: directory)
                return nil
            } catch let problem as WorktreeRepairProblem {
                return problem
            }
        }

        #expect(try await problem(live, repository.sibling("新处")) == .notNeeded)
        #expect(try await problem(moved, repository.sibling("不存在")) == .directoryMissing)
        #expect(try await problem(moved, repository.sibling("空")) == .gitFileMissing)
        #expect(try await problem(moved, other.sibling("主 仓库")) == .gitFileUnreadable)
        #expect(try await problem(moved, other.sibling("外人")) == .otherRepository)

        #expect(try await problem(moved, repository.sibling("新处")) == nil)
    }
}

// MARK: - WorktreeRepository

/// 有一个提交与 feature 分支的仓库，放在临时目录里的子目录中，工作树建在它旁边。
private struct WorktreeRepository {
    /// 临时目录。
    let root: URL

    /// 仓库的执行器。
    let runner: GitRunner

    /// 用隔离配置创建仓库与工作树所需的提交。
    init(_ temporary: TemporaryRepository) async throws {
        root = temporary.directory
        let location = root.appending(path: "主 仓库")

        try FileManager.default.createDirectory(at: location, withIntermediateDirectories: true)
        try await RepositoryTemplate.create(at: location)
        runner = temporary.runner(at: location.path)

        _ = try await runner.run(["commit", "--allow-empty", "-m", "第一个提交"])
        _ = try await runner.run(["branch", "feature"])
    }

    /// 临时目录里与仓库并列的路径，按 Git 的写法解析掉符号链接。
    func sibling(_ name: String) -> String {
        root.resolvingSymlinksInPath().appending(path: name).path
    }
}
