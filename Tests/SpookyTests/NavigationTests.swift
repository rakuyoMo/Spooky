import Foundation
import Testing

@testable import Spooky
@testable import SpookyMacAdapters

/// 后退 / 前进记录与视图引用：桥接层往返编码（含 NFD、远端与 Windows 盘符）、结构化错误及 ``NavigationHistory`` 写时复制语义。
@MainActor
struct NavigationTests {
    /// 测试用的本机仓库位置。
    private static let local = RepositoryLocation.local(path: "/tmp/spooky repo")

    /// 每种视图引用写成文字再解析回来不变：窗口恢复与链接都靠它还原到同一个视图。
    /// 服务器仓库的位置写作 “主机别名:路径”，Windows 盘符路径附带显式类型标记往返。
    @Test("视图引用的文字形式往返不变")
    func referenceRoundTrip() throws {
        let remote = RepositoryLocation.remote(host: "b", path: "/srv/git/app & co")
        let windows = RepositoryLocation.local(path: #"C:\Project\Repo"#)

        // 路径与引用名里有查询的分隔字符、空格、中文与 NFD 字符
        let path = "dir a/e\u{301} [1]&x=y+z#.txt"

        let references: [ViewReference] = [
            .repositories,
            .repository(Self.local, .workingCopy),
            .repository(remote, .history(references: [])),
            .repository(remote, .history(references: ["refs/heads/a&b", "refs/heads/功能"])),
            .repository(Self.local, .commit("0123456789abcdef0123456789abcdef01234567")),
            .repository(Self.local, .stashes),
            .repository(Self.local, .reflog),
            .repository(Self.local, .branchesReview),
            .repository(remote, .settings),
            .repository(remote, .remote("origin")),
            .repository(Self.local, .fileHistory(path: path)),
            .repository(remote, .file(path: path, revision: nil, mode: .raw)),
            .repository(windows, .file(path: path, revision: "abc123", mode: .blame)),
        ]

        for reference in references {
            let parsed = try ViewReference.parse(reference.string)
            #expect(parsed == reference)
        }

        // NFD 路径逐字节保持原样，按路径查找树里的对象才不会落空
        let file = ViewReference.repository(Self.local, .fileHistory(path: path))

        guard case .repository(_, .fileHistory(let parsed)) = try ViewReference.parse(file.string) else {
            Issue.record("文件历史的引用没有解析回来")
            return
        }

        #expect(Array(parsed.utf8) == Array(path.utf8))

        // 服务器仓库写作主机别名加路径，本机仓库只写路径
        let server = ViewReference.repository(.remote(host: "b", path: "/srv/app"), .workingCopy)

        #expect(server.string == "repository?location=b:/srv/app&view=workingCopy")
        #expect(RepositoryLocation(displayPath: "b:/srv/app", legacyPOSIX: true) == .remote(host: "b", path: "/srv/app"))
        #expect(RepositoryLocation(displayPath: "/Users/me/app") == .local(path: "/Users/me/app"))
        #expect(RepositoryLocation(displayPath: #"C:\Project\Repo"#) == windows)
    }

    /// 读不懂的文字按类别返回结构化 ``ViewReferenceError``，可空构造器统一返回 nil。
    @Test("无法识别的视图引用返回结构化错误并解析为 nil")
    func invalidReferences() {
        let cases: [(String, ViewReferenceError)] = [
            ("", .malformedReference),
            ("repository?location=/tmp/a%ZZ&view=workingCopy", .malformedReference),
            ("settings", .unknownKind),
            ("repository", .invalidLocation),
            ("repository?view=workingCopy", .invalidLocation),
            ("repository?location=relative/app&view=workingCopy", .invalidLocation),
            ("repository?location=-oProxyCommand%3Dx:/app&view=workingCopy", .invalidLocation),
            ("repository?location=/tmp/app", .invalidDestination),
            ("repository?location=/tmp/app&view=unknown", .invalidDestination),
            ("repository?location=/tmp/app&view=commit", .invalidDestination),
            ("repository?location=/tmp/app&view=remote&remote=", .invalidDestination),
            ("repository?location=/tmp/app&view=file", .invalidDestination),
        ]

        for (string, expected) in cases {
            #expect(ViewReference(string: string) == nil, "不应解析：\(string)")

            #expect(throws: expected) {
                try ViewReference.parse(string)
            }
        }
    }

    /// 验证 ``NavigationHistory`` 的写时复制值语义：拷贝后各自记录与后退/前进互不影响。
    @Test("导航历史桥接支持写时复制值语义")
    func historyCopyOnWriteSemantics() {
        var history = NavigationHistory()
        let first = ViewReference.repositories
        let second = ViewReference.repository(Self.local, .workingCopy)
        let third = ViewReference.repository(Self.local, .stashes)
        let branch = ViewReference.repository(Self.local, .reflog)

        history.record(first)
        history.record(second)
        history.record(third)

        // 复制后先退回第二步再记录新分支，原历史仍停留在第三步且不受截断影响
        var copy = history

        #expect(copy.goBack() == second)

        copy.record(branch)

        #expect(copy.entries == [first, second, branch])
        #expect(copy.current == branch)
        #expect(!copy.canGoForward)

        #expect(history.entries == [first, second, third])
        #expect(history.current == third)
        #expect(history.previous == second)
        #expect(history.goBack() == second)
        #expect(history.goForward() == third)
    }
}
