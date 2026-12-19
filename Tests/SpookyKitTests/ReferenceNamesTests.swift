import Foundation
import Testing

@testable import SpookyMacAdapters

/// 分支、标签、远端名、refspec 与远端地址在写入前按 Git 规则校验：注入、控制字符与歧义名字一律拒绝。
struct ReferenceNamesTests {
    /// 远端地址无法换算成网页时，错误保留可识别的地址并去掉口令。
    @Test("无法打开远端网页的错误保留脱敏地址")
    func browserFailureRedactsPassword() {
        let error = ReferenceError.noWebAddress(remoteAddress: "custom://user:password@example.com/team/repo")

        guard case .noWebAddress(let address) = error else {
            Issue.record("应返回无法打开网页的错误")
            return
        }

        #expect(address == "custom://user:[REDACTED]@example.com/team/repo")
    }

    /// Rust 传来的分支校验错误保留可本地化原因与 Git 退出码。
    @Test("分支名校验经 FFI 保留 Git 拒绝的原因")
    func branchNameFailure() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()
        let refs = RepositoryReferences(runner: fixture.runner)

        let rejected = try await #require(throws: ReferenceError.self) {
            try await refs.validate(name: "a/.b")
        }

        guard case .invalidName("a/.b", .component, let output?) = rejected else {
            Issue.record("应带上 Git 的结果：\(rejected)")
            return
        }

        #expect(output.exitCode == 128)
        #expect(String(decoding: output.standardError, as: UTF8.self).contains("is not a valid branch name"))
    }

    /// 网页地址：SSH、scp 写法与 git 协议换成 HTTPS 并去掉端口，HTTP(S) 保留端口，用户名、口令与 .git 后缀都去掉；
    /// 本机路径、file 协议、不认识的协议与没有仓库路径的地址都换算不出网页地址。
    @Test("远端地址换算网页地址与换算不出的地址")
    func webURLs() {
        let cases = [
            ("git@github.com:owner/repo.git", "https://github.com/owner/repo"),
            ("github.com:owner/repo", "https://github.com/owner/repo"),
            ("ssh://git@example.com:2222/team/project.git", "https://example.com/team/project"),
            ("git+ssh://example.com/team/project.git/", "https://example.com/team/project"),
            ("git://example.com/project.git", "https://example.com/project"),
            ("https://user:secret@example.com:8443/group/sub/repo.git", "https://example.com:8443/group/sub/repo"),
            ("http://example.com/repo", "http://example.com/repo"),
            ("https://example.com/仓库.git", "https://example.com/%E4%BB%93%E5%BA%93"),
            ("git@example.com:/srv/git/repo.git", "https://example.com/srv/git/repo"),
        ]

        for (remote, expected) in cases {
            #expect(RemoteConfiguration.webURL(for: remote)?.absoluteString == expected, "\(remote)")
        }

        // 换算不出网页地址的远端地址
        let remotes = [
            "/srv/git/repo.git", "../remote.git", "file:///srv/repo.git", "ftp://example.com/x.git",
            "https://example.com/", "git@example.com:", "C/x:y",
        ]

        for remote in remotes {
            #expect(RemoteConfiguration.webURL(for: remote) == nil, "不应换算出网页地址：\(remote)")
        }
    }

}
