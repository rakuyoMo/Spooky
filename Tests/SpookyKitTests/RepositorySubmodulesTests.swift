import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositorySubmodulesTests

/// 子模块：清单把 `.gitmodules`、本地配置、索引与 `submodule status` 合在一起，配置不完整的子模块同样列出；
/// 增删改移、初始化、更新、同步与修复都在父仓库所在的机器上由 Git 完成。
struct RepositorySubmodulesTests {
    /// 添加后列出一个干净的子模块；子模块里的改动与检出别的提交分别反映在概况与状态里。
    /// 子模块读得出父仓库的工作区、认得出自己的工作树；子模块的选项写进 `.gitmodules` 或本地配置，本地优先。
    @Test("添加、列出与概况，父仓库与选项")
    func addListAndSummary() async throws {
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        let repositories = try await SubmoduleRepositories(temporary)
        let submodules = RepositorySubmodules(runner: repositories.parent)

        try await submodules.add(url: repositories.upstreamPath, path: "依赖/my lib", reusesGitDirectory: false)

        var list = try await submodules.list()
        #expect(list.count == 1)

        let added = try #require(list.first)
        #expect(added.name == "依赖/my lib")
        #expect(added.path == "依赖/my lib")
        #expect(added.isValid && added.isInitialized && !added.needsSynchronizing)
        #expect(added.state == .clean)
        #expect(added.pointer == repositories.upstreamHead)
        #expect(added.checkedOut == repositories.upstreamHead)
        #expect(try await submodules.summary(of: added) == SubmoduleSummary(changes: 0, ahead: 0, behind: 0))

        // 只读的核对放在改动子模块之前
        try await Self.superproject(of: added, in: temporary, repositories)

        // 子模块里多一个未跟踪文件、检出上一个提交
        try Data("x\n".utf8).write(to: repositories.parentURL.appending(path: "依赖/my lib/新 文件.txt"))
        _ = try await repositories.parent.run(["-C", "依赖/my lib", "checkout", "-q", "HEAD~1"])

        list = try await submodules.list()
        let updated = try #require(list.first)
        #expect(updated.state == .updated)
        #expect(updated.pointer == repositories.upstreamHead)
        #expect(updated.checkedOut != repositories.upstreamHead)
        #expect(try await submodules.summary(of: updated) == SubmoduleSummary(changes: 1, ahead: 0, behind: 1))

        // 分离 HEAD 时没有当前分支，所指提交就是检出的提交的标签是当前版本
        _ = try await repositories.parent.run(["-C", "依赖/my lib", "tag", "旧版"])
        let revisions = try await submodules.revisions(of: updated)
        #expect(
            revisions == [
                SubmoduleRevision(reference: "refs/heads/main", isCurrent: false),
                SubmoduleRevision(reference: "refs/tags/旧版", isCurrent: true),
            ]
        )

        // 分离 HEAD 时版本的名字是指向该提交、按名称排在最前的标签；指针所指的提交没有标签时没有名字。
        // 名称按系统区域比较，数字开头的名字在各区域都排在汉字与字母前
        let checkedOut = try #require(updated.checkedOut)
        _ = try await repositories.parent.run(["-C", "依赖/my lib", "tag", "1.0"])
        #expect(try await submodules.revisionName(of: updated, commit: checkedOut) == "1.0")
        #expect(try await submodules.revisionName(of: updated, commit: repositories.upstreamHead) == nil)

        try await submodules.checkout(try #require(revisions.first), in: updated)

        let clean = try #require(try await submodules.list().first)
        #expect(clean.state == .clean)

        // HEAD 停在分支上时，不论称呼哪个提交都是这个分支名
        #expect(try await submodules.revisionName(of: clean, commit: repositories.upstreamHead) == "main")
        #expect(try await submodules.revisionName(of: clean, commit: checkedOut) == "main")

        // 设下的 ignore 会改变状态的读数，选项放在最后
        try await Self.options(of: submodules)
    }

    /// 有指针缺少配置、有配置缺少指针时都列出并标出原因，修复后回到完整状态。
    @Test("配置不完整与修复")
    func incompleteAndRepair() async throws {
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        let repositories = try await SubmoduleRepositories(temporary)
        let submodules = RepositorySubmodules(runner: repositories.parent)

        // 把一个克隆直接加进索引，只有指针没有 .gitmodules 的段
        _ = try await repositories.parent.run(["clone", "-q", repositories.upstreamPath, "内 嵌"])
        _ = try await repositories.parent.run(["add", "内 嵌"])

        var embedded = try #require(try await submodules.list().first)
        #expect(embedded.problem == .missingConfiguration)
        #expect(embedded.name == "内 嵌")

        try await submodules.repair(embedded)
        embedded = try #require(try await submodules.list().first)
        #expect(embedded.isValid && embedded.isInitialized)
        #expect(embedded.shared?.url == repositories.upstreamPath)
        #expect(embedded.state == .clean)

        // 去掉索引里的指针，只剩 .gitmodules 的段
        _ = try await repositories.parent.run(["rm", "-q", "--cached", "--", "内 嵌"])
        embedded = try #require(try await submodules.list().first)
        #expect(embedded.problem == .missingPointer)
        #expect(embedded.pointer == nil)

        try await submodules.repair(embedded)
        embedded = try #require(try await submodules.list().first)
        #expect(embedded.isValid)
        #expect(embedded.pointer == repositories.upstreamHead)
    }

}

// MARK: - Parsing

extension RepositorySubmodulesTests {
    /// 段名可以含句点，没有值的布尔键算 true，没有段名的键不属于任何子模块，格式错误时抛出；
    /// 相对地址按 Git 的规则逐级换算：网址与路径按 “/” 去掉一级，scp 写法去到主机时以 “:” 连接。
    @Test("解析子模块配置，换算相对地址")
    func parseSettingsAndURLs() throws {
        let output = Data(
            "submodule.recurse\ntrue\0submodule.a.b.path\nlib/a.b\0submodule.a.b.url\n../a\0"
                .appending("submodule.a.b.fetchrecursesubmodules\0submodule.c.ignore\nDirty\0").utf8
        )

        let settings = try RepositorySubmodules.parseSettings(output)

        #expect(settings.map(\.name) == ["a.b", "c"])

        #expect(
            settings[0].settings
                == SubmoduleSettings(path: "lib/a.b", url: "../a", fetchRecurseSubmodules: "true")
        )

        #expect(settings[1].settings.ignore == "Dirty")
        #expect(SubmoduleIgnoreMode(configValue: "Dirty") == .dirty)
        #expect(try RepositorySubmodules.parseSettings(Data()).isEmpty)

        #expect(throws: RepositoryReadError.self) {
            try RepositorySubmodules.parseSettings(Data("core.bare\n".utf8))
        }

        // 相对地址的换算
        let resolved = { (url: String, base: String) in
            RepositorySubmodules.resolvedURL(url, base: base)
        }

        #expect(resolved("../lib", "https://example.com/a/b/super.git") == "https://example.com/a/b/lib")
        #expect(resolved("./lib/", "https://example.com/a/") == "https://example.com/a/lib")
        #expect(resolved("../../x.git", "git@example.com:team/repo.git") == "git@example.com:x.git")
        #expect(resolved("../lib", "/srv/git/super") == "/srv/git/lib")
        #expect(resolved("../lib", "super") == "lib")
        #expect(resolved("../../lib", "super") == nil)
        #expect(resolved("https://example.com/x", "/srv") == "https://example.com/x")
    }

    /// 指针只留下模式为 160000 的，冲突中的指针没有提交，路径原样保留；
    /// 状态行按已知路径切分：路径里的空格、换行与括号不影响切分，提交长度随对象格式变化。
    /// 在子模块里执行的 `-C <路径>` 不影响读写判断与认证用的子命令名，只有读取子模块状态的 `submodule--helper status` 是读取。
    @Test("解析子模块指针与状态，子模块命令的调度")
    func parseGitlinksAndStatus() throws {
        let gitlinks = try RepositorySubmodules.parseGitlinks(
            Data("100644 aaaa 0\ta.txt\0160000 bbbb 0\t子 模块/x\0160000 cccc 2\t冲突\0160000 dddd 3\t冲突\0".utf8)
        )

        #expect(gitlinks.count == 2)
        #expect(gitlinks["子 模块/x"] == "bbbb")
        #expect(gitlinks["冲突"] == .some(nil))

        #expect(throws: RepositoryReadError.self) {
            try RepositorySubmodules.parseGitlinks(Data("160000 x 0\0".utf8))
        }

        // 状态行
        let sha256 = String(repeating: "a", count: 64)

        let output = Data(
            (
                "+\(sha256) 路 径 (x) (heads/main)\n-bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb 换\n行\n"
                    + "U0000000000000000000000000000000000000000 冲突\n"
            ).utf8
        )

        let records = try RepositorySubmodules.parseStatus(output, paths: ["路 径 (x)", "换\n行", "冲突", "路"])

        #expect(records["路 径 (x)"] == RepositorySubmodules.StatusRecord(state: .updated, commit: sha256))
        #expect(records["换\n行"]?.state == .uninitialized)
        #expect(records["冲突"]?.state == .unmerged)
        #expect(records["路"] == nil)

        #expect(throws: RepositoryReadError.self) {
            try RepositorySubmodules.parseStatus(Data("*abc lib\n".utf8), paths: ["lib"])
        }

        #expect(throws: RepositoryReadError.self) {
            try RepositorySubmodules.parseStatus(Data(" abc other\n".utf8), paths: ["lib"])
        }

        // 命令的调度
        let statusCommand = RepositorySubmodules.statusCommand

        #expect(GitCommand.isReadOnly(statusCommand))
        #expect(GitCommand.isReadOnly(["--literal-pathspecs"] + statusCommand + ["--", "lib"]))
        #expect(!GitCommand.isReadOnly(["submodule", "update", "--init"]))
        #expect(GitCommand.isReadOnly(["-C", "config", "config", "-z", "--local", "--get-regexp", "x"]))
        #expect(GitCommand.isReadOnly(["-C", "lib", "status", "--porcelain=v2"]))
        #expect(!GitCommand.isReadOnly(["-C", "lib", "checkout", "main"]))
        #expect(GitCommand.command(in: ["-C", "lib", "fetch", "--all"]) == "fetch")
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

        // 子模块里 Git 把主工作树写成 Git 目录，清单换成工作区根目录并认作当前工作树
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
        #expect(lib.shared?.fetchRecurseSubmodules == "false")
        #expect(lib.ignoreMode == .dirty)
        #expect(lib.updateStrategy == .rebase)

        try await submodules.set(.fetchRecurseSubmodules, to: nil, for: lib, in: .local)
        try await submodules.set(.ignore, to: nil, for: lib, in: .local)

        lib = try #require(try await submodules.list().first)
        #expect(lib.fetchMode == .never)
        #expect(lib.ignoreMode == .dirty)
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
