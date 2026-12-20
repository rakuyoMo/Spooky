import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositorySubmodulesTests

/// 验证 `RepositorySubmodules` 经 `SpookyServices` 的 FFI 薄桥接往返、配置枚举解析桥接，
/// 以及 `SubmoduleError` 经 `RustErrorMapping` 与 `CoreFailure` 的结构化映射。
struct RepositorySubmodulesTests {
    /// 覆盖 `add`、`list`、`summary`、`revisions`、`revisionName`、`checkout`、`superproject` 与选项设置往返。
    @Test("子模块关键服务 FFI 往返：添加、列表、概况、版本、父仓库与选项")
    func addListAndSummaryBridge() async throws {
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        let repositories = try await SubmoduleRepositories(temporary)
        let submodules = RepositorySubmodules(runner: repositories.parent)

        try await submodules.add(url: repositories.upstreamPath, path: "依赖/my lib", reusesGitDirectory: false)

        let added = try #require(try await submodules.list().first)
        #expect(added.name == "依赖/my lib")
        #expect(added.state == .clean)
        #expect(added.pointer == repositories.upstreamHead)
        #expect(try await submodules.summary(of: added) == SubmoduleSummary(changes: 0, ahead: 0, behind: 0))

        // 验证 `superproject` 与 `RepositoryWorktrees` 跨服务联动。
        try await Self.superproject(of: added, in: temporary, repositories)

        // 子模块新增未跟踪文件并切至旧提交，验证 `summary` / `revisions` / `revisionName` / `checkout` 往返。
        try Data("x\n".utf8).write(to: repositories.parentURL.appending(path: "依赖/my lib/新 文件.txt"))
        _ = try await repositories.parent.run(["-C", "依赖/my lib", "checkout", "-q", "HEAD~1"])

        let updated = try #require(try await submodules.list().first)
        #expect(updated.state == .updated)
        #expect(try await submodules.summary(of: updated) == SubmoduleSummary(changes: 1, ahead: 0, behind: 1))

        let revisions = try await submodules.revisions(of: updated)
        #expect(revisions == [SubmoduleRevision(reference: "refs/heads/main", isCurrent: false)])

        try await submodules.checkout(try #require(revisions.first), in: updated)

        let clean = try #require(try await submodules.list().first)
        #expect(clean.state == .clean)
        #expect(try await submodules.revisionName(of: clean, commit: repositories.upstreamHead) == "main")

        // 验证 `.shared` / `.local` 选项读写与 `SubmoduleFetchMode` / `IgnoreMode` / `UpdateStrategy` 枚举桥接。
        try await Self.options(of: submodules)
    }

    /// 核对 `SubmoduleFetchMode`、`SubmoduleIgnoreMode`、`SubmoduleUpdateStrategy` 桥接，
    /// 以及 `SubmoduleError` 全变体的 FFI 抛出与 `CoreFailure` 分类映射。
    @Test("子模块枚举桥接、SubmoduleError 映射与 CoreFailure 归类")
    func enumsAndErrorMapping() async throws {
        // 1. 验证配置值枚举解析 FFI 桥接。
        #expect(SubmoduleFetchMode(configValue: "yes") == .always)
        #expect(SubmoduleFetchMode(configValue: "on-demand") == .onDemand)
        #expect(SubmoduleFetchMode(configValue: "off") == .never)
        #expect(SubmoduleFetchMode(configValue: "unknown") == nil)

        #expect(SubmoduleIgnoreMode(configValue: "Dirty") == .dirty)
        #expect(SubmoduleIgnoreMode(configValue: "none") == .nothing)
        #expect(SubmoduleIgnoreMode(configValue: "unknown") == nil)

        #expect(SubmoduleUpdateStrategy(configValue: "Rebase") == .rebase)
        #expect(SubmoduleUpdateStrategy(configValue: "!cmd") == nil)

        // 2. 验证 `CoreFailure` 对 `SubmoduleError` 全变体的归类。
        let cases: [(SubmoduleError, SubmoduleFailureReason)] = [
            (.gitDirectoryExists(name: "lib"), .gitDirectoryExists),
            (.localModifications, .localModifications),
            (.nameInUse("other"), .nameInUse),
            (.missingRemoteURL, .missingRemoteURL),
        ]

        for (error, reason) in cases {
            let failure = CoreFailure(error: error, opening: false, location: nil, writing: true)
            #expect(failure.kind == .repository)
            #expect(failure.reason == .submodule(reason))
        }

        // 3. 验证真实 FFI 路径抛出 `SubmoduleError` 各变体。
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        let repositories = try await SubmoduleRepositories(temporary)
        let submodules = RepositorySubmodules(runner: repositories.parent)

        try await submodules.add(url: repositories.upstreamPath, path: "lib", reusesGitDirectory: false)
        try await submodules.add(url: repositories.upstreamPath, path: "other", reusesGitDirectory: false)

        let lib = try #require(try await submodules.list().first { $0.path == "lib" })

        await #expect(throws: SubmoduleError.nameInUse("other")) {
            try await submodules.rename(lib, to: "other")
        }

        try Data("dirty\n".utf8).write(to: repositories.parentURL.appending(path: "lib/dirty.txt"))

        await #expect(throws: SubmoduleError.localModifications) {
            try await submodules.delete(lib, keepsWorkingTree: false, force: false)
        }

        try await submodules.delete(lib, keepsWorkingTree: false, force: true)

        await #expect(throws: SubmoduleError.gitDirectoryExists(name: "lib")) {
            try await submodules.add(url: repositories.upstreamPath, path: "lib", reusesGitDirectory: false)
        }

        await #expect(throws: SubmoduleError.missingRemoteURL) {
            let missing = Submodule(
                name: "ghost",
                path: "ghost",
                shared: nil,
                local: nil,
                pointer: nil,
                checkedOut: nil,
                state: .uninitialized,
                problem: .missingPointer,
                needsSynchronizing: false
            )
            try await submodules.repair(missing)
        }
    }
}

// MARK: - Steps

extension RepositorySubmodulesTests {
    /// 本仓库作为子模块时读出父仓库的工作区，不是子模块时为 nil；子模块自己的工作树清单认得出它自己。
    private static func superproject(
        of submodule: Submodule,
        in temporary: TemporaryRepository,
        _ repositories: SubmoduleRepositories
    ) async throws {
        let childRunner = temporary.submoduleRunner(
            at: repositories.parentURL.appending(path: submodule.path).path
        )

        let parent = try #require(try await RepositorySubmodules(runner: childRunner).superproject())
        #expect(parent.hasSuffix("/父 仓库"))
        #expect(try await RepositorySubmodules(runner: repositories.parent).superproject() == nil)

        // 子模块里 Git 把主工作树写成 Git 目录，清单换成工作区根目录并认作当前工作树。
        let worktrees = try await RepositoryWorktrees(runner: childRunner).list()
        #expect(worktrees.count == 1)
        #expect(worktrees[0].isCurrent && worktrees[0].path.hasSuffix("/父 仓库/" + submodule.path))
    }

    /// 选项写进 `.gitmodules` 或本地配置，本地优先；删除没有设置的选项不报错。
    private static func options(of submodules: RepositorySubmodules) async throws {
        var lib = try #require(try await submodules.list().first)
        #expect(lib.fetchMode == nil && lib.ignoreMode == nil && lib.updateStrategy == nil)

        try await submodules.set(.fetchRecurseSubmodules, to: "false", for: lib, in: .shared)
        try await submodules.set(.ignore, to: "dirty", for: lib, in: .shared)
        try await submodules.set(.update, to: "rebase", for: lib, in: .local)
        try await submodules.set(.fetchRecurseSubmodules, to: "on-demand", for: lib, in: .local)

        lib = try #require(try await submodules.list().first)
        #expect(lib.fetchMode == .onDemand)
        #expect(lib.ignoreMode == .dirty)
        #expect(lib.updateStrategy == .rebase)

        try await submodules.set(.fetchRecurseSubmodules, to: nil, for: lib, in: .local)

        lib = try #require(try await submodules.list().first)
        #expect(lib.fetchMode == .never)
    }
}

// MARK: - SubmoduleRepositories

/// 一个有两个提交的上游仓库与一个有一个提交的父仓库，都在同一个临时目录里。
struct SubmoduleRepositories {
    /// 上游仓库的绝对路径。
    let upstreamPath: String

    /// 上游仓库最新提交的哈希。
    let upstreamHead: String

    /// 父仓库的位置。
    let parentURL: URL

    /// 父仓库的执行器。
    let parent: GitRunner

    /// 建出两个仓库，提交身份写进各自的本地配置。
    init(_ temporary: TemporaryRepository) async throws {
        let upstreamURL = temporary.directory.appending(path: "上游 lib")
        parentURL = temporary.directory.appending(path: "父 仓库")
        upstreamPath = upstreamURL.path

        let upstream = temporary.submoduleRunner(at: upstreamURL.path)
        parent = temporary.submoduleRunner(at: parentURL.path)

        for (runner, url) in [(upstream, upstreamURL), (parent, parentURL)] {
            try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
            _ = try await runner.run(["-c", "init.templateDir=", "init", "-q", "-b", "main"])
            _ = try await runner.run(["config", "--local", "user.name", "Spooky Test"])
            _ = try await runner.run(["config", "--local", "user.email", "spooky@example.invalid"])
            _ = try await runner.run(["config", "--local", "commit.gpgSign", "false"])
        }

        for (index, content) in ["一\n", "二\n"].enumerated() {
            try Data(content.utf8).write(to: upstreamURL.appending(path: "a.txt"))
            _ = try await upstream.run(["add", "a.txt"])
            _ = try await upstream.run(["commit", "-q", "-m", "第 \(index + 1) 个提交"])
        }

        try Data("父\n".utf8).write(to: parentURL.appending(path: "README"))
        _ = try await parent.run(["add", "README"])
        _ = try await parent.run(["commit", "-q", "-m", "父仓库"])

        upstreamHead = String(decoding: try await upstream.run(["rev-parse", "HEAD"]), as: UTF8.self)
            .trimmingCharacters(in: .newlines)
    }
}

// MARK: - TemporaryRepository

extension TemporaryRepository {
    /// 允许以本机路径克隆子模块的隔离执行器：Git 默认不许子模块经 file 协议克隆。
    func submoduleRunner(at path: String) -> GitRunner {
        GitRunner(
            location: .local(path: path),
            executablePath: "/usr/bin/git",
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": "/dev/null",
                "GIT_CONFIG_SYSTEM": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_PARAMETERS": nil,
                "GIT_CONFIG_COUNT": "1",
                "GIT_CONFIG_KEY_0": "protocol.file.allow",
                "GIT_CONFIG_VALUE_0": "always",
                "GIT_ATTR_NOSYSTEM": "1",
            ])
        )
    }
}
