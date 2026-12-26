import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositorySubmodulesTests

/// 验证 `RepositorySubmodules` 经 `SpookyServices` 的 FFI 薄桥接往返、配置枚举解析桥接，
/// 以及 `SubmoduleError` 经 `RustErrorMapping` 与 `CoreFailure` 的结构化映射。
struct RepositorySubmodulesTests {
    /// 覆盖 `add`、`list`、`summary`、`superproject`、`set` 与 `delete` 的关键 FFI 往返。
    @Test("子模块核心服务 FFI 往返：添加、列表、概况、父仓库与选项")
    func addListAndSummaryBridge() async throws {
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        let repositories = try await SubmoduleRepositories(temporary)
        let submodules = RepositorySubmodules(runner: repositories.parent)

        try await submodules.add(url: repositories.upstreamPath, path: "依赖/my lib", reusesGitDirectory: false)

        var added = try #require(try await submodules.list().first)

        #expect(added.name == "依赖/my lib")
        #expect(added.state == .clean)
        #expect(added.pointer == repositories.upstreamHead)
        #expect(try await submodules.summary(of: added) == SubmoduleSummary(changes: 0, ahead: 0, behind: 0))

        // 验证作为子模块时可读出父仓库路径，主仓库调用则为 nil。
        let childRunner = temporary.submoduleRunner(at: repositories.parentURL.appending(path: added.path).path)
        let parent = try #require(try await RepositorySubmodules(runner: childRunner).superproject())

        #expect(parent.hasSuffix("/父 仓库"))
        #expect(try await RepositorySubmodules(runner: repositories.parent).superproject() == nil)

        // 验证 `.shared` / `.local` 配置读写优先顺序。
        try await submodules.set(.fetchRecurseSubmodules, to: "false", for: added, in: .shared)
        try await submodules.set(.fetchRecurseSubmodules, to: "on-demand", for: added, in: .local)
        added = try #require(try await submodules.list().first)
        #expect(added.fetchMode == .onDemand)

        // 前序写入 `.shared` 修改了 `.gitmodules` 工作区副本，需先暂存后再执行 `git rm`。
        _ = try await repositories.parent.run(["add", ".gitmodules"])
        try await submodules.delete(added, keepsWorkingTree: false, force: true)
        #expect(try await submodules.list().isEmpty)
    }

    /// 核对 `SubmoduleFetchMode`、`SubmoduleIgnoreMode`、`SubmoduleUpdateStrategy` 桥接，
    /// 以及 `SubmoduleError` 全变体的 FFI 抛出与 `CoreFailure` 分类映射。
    @Test("子模块枚举桥接、SubmoduleError 映射与 CoreFailure 归类")
    func enumsAndErrorMapping() async throws {
        #expect(SubmoduleFetchMode(configValue: "yes") == .always)
        #expect(SubmoduleFetchMode(configValue: "on-demand") == .onDemand)
        #expect(SubmoduleFetchMode(configValue: "unknown") == nil)

        #expect(SubmoduleIgnoreMode(configValue: "Dirty") == .dirty)
        #expect(SubmoduleUpdateStrategy(configValue: "Rebase") == .rebase)
        #expect(SubmoduleUpdateStrategy(configValue: "!cmd") == nil)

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

        // 验证 FFI 路径抛回 `SubmoduleError.missingRemoteURL`。
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        try await temporary.initialize()
        _ = try await temporary.runner.run(["commit", "--allow-empty", "-m", "root"])

        let submodules = RepositorySubmodules(runner: temporary.runner)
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

        await #expect(throws: SubmoduleError.missingRemoteURL) {
            try await submodules.repair(missing)
        }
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
