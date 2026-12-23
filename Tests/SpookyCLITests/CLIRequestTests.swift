import Foundation
import SpookyDomain
import Testing
import TestSupport

@testable import SpookyCLI
@testable import SpookyMacAdapters

// MARK: - CLIRequestTests

/// 命令行选择器与生成的链接都遵循 App 的真实解析规则。
struct CLIRequestTests {
    /// 解析后的请求保留目录参数、视图选择与参数顺序。
    @Test("解析目录与视图选择器")
    func parsesArguments() throws {
        let request = try CLIRequest(arguments: ["--view", "history", "目录"])

        #expect(request.repositoryPath == "目录")
        #expect(request.destination == .view("history"))
        #expect(!request.displaysHelp)
    }

    /// 未写目录时使用当前目录；长、短帮助选项都能独立解析。
    @Test("默认目录与帮助选项")
    func defaultsAndHelp() throws {
        let request = try CLIRequest(arguments: [])
        let help = try CLIRequest(arguments: ["--help"])
        let shortHelp = try CLIRequest(arguments: ["-h"])

        #expect(request.repositoryPath == ".")
        #expect(help.displaysHelp)
        #expect(shortHelp.displaysHelp)
    }

    /// 视图名限于不需要额外选择参数的主视图，选择器只能出现一个。
    @Test("拒绝不支持的视图与冲突选择器")
    func rejectsInvalidSelections() {
        #expect(throws: CLIError.self) {
            try CLIRequest(arguments: ["--view", "remote"])
        }

        #expect(throws: CLIError.self) {
            try CLIRequest(arguments: ["--branch", "main", "--commit", "abc"])
        }

        #expect(throws: CLIError.self) {
            try CLIRequest(arguments: ["--view"])
        }

        #expect(throws: CLIError.self) {
            try CLIRequest(arguments: ["--branch", "--commit"])
        }
    }

    /// URLQueryItem 转义特殊字符，且 App 解析器还原分支与仓库路径。
    @Test("生成的链接保留特殊字符")
    func preservesSpecialCharacters() throws {
        let request = try CLIRequest(arguments: ["--branch", "feature/a & #1", "目录 #&"])
        let url = try request.url(repositoryRoot: "/tmp/仓 库 #&")

        guard case .open(.local(let path), .history(let references))? = SpookyURL(url) else {
            Issue.record("生成的链接未被 App 解析为本机仓库历史")
            return
        }

        #expect(path == "/tmp/仓 库 #&")
        #expect(references == ["refs/heads/feature/a & #1"])
    }

    /// commit 选择器沿用链接协议，不在 CLI 重复解释提交哈希。
    @Test("提交选择器使用 App 的提交视图")
    func commitDestination() throws {
        let request = try CLIRequest(arguments: ["--commit", "deadbeef"])
        let url = try request.url(repositoryRoot: "/tmp/repo")

        #expect(SpookyURL(url) == .open(.local(path: "/tmp/repo"), .commit("deadbeef")))
    }

    /// 共享 ``SpookyURL`` 桥接应拒绝相对路径等无效根路径，并无损往返 Windows 风格与特殊字符路径。
    @Test("无效或相对根目录抛出 invalidLink 且 Windows 路径可往返")
    func validatesRootsAndSupportsWindowsPaths() throws {
        let request = try CLIRequest(arguments: ["--view", "settings"])

        for invalidRoot in ["", "relative/path", "host:/srv/app"] {
            #expect(throws: CLIError.invalidLink) {
                try request.url(repositoryRoot: invalidRoot)
            }
        }

        let windowsRoot = #"C:\Users\alice\仓 库 #&"#
        let url = try request.url(repositoryRoot: windowsRoot)

        #expect(SpookyURL(url) == .open(.local(path: windowsRoot), .settings))
    }

    /// 当前目录、相对子目录与绝对子目录都由 Git 归一到同一仓库根目录。
    @Test("从仓库目录与子目录生成根目录链接")
    func resolvesRepositoryRoot() async throws {
        let temporary = FileManager.default.temporaryDirectory.appending(path: "spooky-cli-\(UUID())")
        let root = temporary.appending(path: "仓 库 #&")
        let subdirectory = root.appending(path: "子目录")

        defer { try? FileManager.default.removeItem(at: temporary) }

        try FileManager.default.createDirectory(at: subdirectory, withIntermediateDirectories: true)
        try await RepositoryTemplate.create(at: root)
        let canonicalRoot = try await GitRunner(location: .local(path: root.path)).openLocalRepository().path

        let cases = [
            (arguments: ["."], directory: subdirectory),
            (arguments: ["子目录"], directory: root),
            (arguments: [subdirectory.path], directory: temporary),
        ]

        for testCase in cases {
            let request = try CLIRequest(arguments: testCase.arguments + ["--view", "history"])
            let url = try await request.resolvedURL(relativeTo: testCase.directory)

            #expect(SpookyURL(url) == .open(.local(path: canonicalRoot), .history(references: [])))
        }
    }
}
