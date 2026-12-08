import Foundation
import Testing

@testable import SpookyMacAdapters

/// 仓库管理详情区的概况读取、描述与身份写入，以及本机新建仓库。
struct RepositorySummaryTests {

    /// 解析失败的提交记录抛错，身份里的姓名可以带空格与引号；
    /// 读取当前分支与本地配置时越过写队列，同一子命令的写入仍然排队。
    @Test("解析最后一次提交与提交人，当前分支与本地配置读取的调度")
    func parsing() throws {
        #expect(try RepositorySummary.commit(from: Data()) == nil)

        #expect(throws: RepositoryReadError.self) {
            try RepositorySummary.commit(from: Data("标题".utf8))
        }

        let identity = RepositorySummary.identity(
            from: Data("Ann “A” O'Neil <ann@example.invalid> 1700000000 +0800\n".utf8)
        )

        #expect(identity == RepositorySummary.Identity(name: "Ann “A” O'Neil", email: "ann@example.invalid"))
        #expect(RepositorySummary.identity(from: Data("broken".utf8)) == nil)

        // 读取越过写队列，同一子命令的写入仍然排队
        #expect(GitCommand.isReadOnly(["branch", "--show-current"]))
        #expect(!GitCommand.isReadOnly(["branch", "-D", "topic"]))
        #expect(GitCommand.isReadOnly(["config", "-z", "--local", "--get-regexp", "^user\\."]))
        #expect(!GitCommand.isReadOnly(["config", "--local", "--unset-all", "user.name"]))
    }
}
