import Foundation
import SpookyMacAdapters
import Testing

@testable import Spooky

// MARK: - SpookyURLTests

/// App 接收的链接：打开本机、远端与 Windows 仓库及视图、克隆、GitHub Desktop 链接，以及结构化拒绝错误。
struct SpookyURLTests {
    /// 有效链接通过桥接往返编码并经 `validatedURL()` 校验无损还原。
    @Test("有效链接的往返编码与解析")
    func validLinksRoundTrip() throws {
        let cases: [(String, SpookyURL)] = [
            (
                "spooky://open?repository=/tmp/app&branch=main",
                .open(.local(path: "/tmp/app"), .history(references: ["refs/heads/main"]))
            ),
            (
                "spooky://open?repository=b:/srv/app&commit=deadbeef",
                .open(.remote(host: "b", path: "/srv/app"), .commit("deadbeef"))
            ),
            (
                "spooky://open?repository=C%3A%5CProject%5CRepo&repositoryKind=local&view=settings",
                .open(.local(path: #"C:\Project\Repo"#), .settings)
            ),
            (
                "spooky://clone?url=https%3A%2F%2Fexample.com%2Frepo.git",
                .clone("https://example.com/repo.git")
            ),
        ]

        for (raw, expected) in cases {
            let parsed = try SpookyURL.parse(raw)

            #expect(parsed == expected)
            #expect(try parsed.validatedURL().absoluteString == parsed.string)
            #expect(try SpookyURL.parse(parsed.validatedURL()) == expected)
        }

        let githubClient = try SpookyURL.parse("x-github-client://openRepo/https://github.com/rakuyoMo/Spooky")
        let githubMac = try SpookyURL.parse("github-mac://openRepo/https://github.com/rakuyoMo/Spooky.git")

        #expect(githubClient == .clone("https://github.com/rakuyoMo/Spooky.git"))
        #expect(githubMac == githubClient)
    }

    /// 位置不是绝对路径、主机别名像选项、视图不认识、地址像选项、网址不在 github.com 或不是仓库主页时返回精确错误。
    @Test("无效或不可信的链接返回结构化错误")
    func rejectedLinks() throws {
        let rejected: [(String, SpookyURLError)] = [
            ("", .malformedURL),
            ("spooky://open?repository=/tmp/a b", .malformedURL),
            ("https://github.com/rakuyoMo/Spooky", .unsupportedScheme),
            ("spooky://delete?repository=/tmp/app", .unsupportedAction),
            ("spooky://open", .invalidRepositoryLocation),
            ("spooky://open?repository=relative/path", .invalidRepositoryLocation),
            ("spooky://open?repository=-oProxyCommand=x:/srv/app", .invalidRepositoryLocation),
            ("spooky://open?repository=/tmp/app&view=nothing", .invalidDestination),
            ("spooky://clone", .invalidCloneURL),
            ("spooky://clone?url=--upload-pack=touch%20/tmp/x", .invalidCloneURL),
            ("x-github-client://openRepo/https://example.com/rakuyoMo/Spooky", .invalidGitHubRepository),
            ("x-github-client://openRepo/http://github.com/rakuyoMo/Spooky", .invalidGitHubRepository),
            ("x-github-client://openRepo/https://github.com/rakuyoMo/Spooky/tree/main", .invalidGitHubRepository),
            ("x-github-client://openRepo/https://github.com/-x/Spooky", .invalidGitHubRepository),
        ]

        for (link, expectedError) in rejected {
            #expect(SpookyURL(string: link) == nil, "应拒绝：\(link)")

            if let url = URL(string: link, encodingInvalidCharacters: false) {
                #expect(SpookyURL(url) == nil, "应拒绝 URL：\(link)")
            }

            #expect(throws: expectedError) {
                try SpookyURL.parse(link)
            }
        }
    }
}
