import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositoryOperationQueueTests

/// 命令分类与队列规则。
struct RepositoryOperationQueueTests {
    /// 路径规格的开关只影响参数解释，读取仍能越过写队列，写入与未知命令仍受写锁保护。
    @Test("路径规格全局选项保留命令分类")
    func pathspecCommands() {
        let cases: [([String], Bool)] = [
            (["status", "--porcelain=v2", "-z"], true),
            (["diff", "--cached", "--", ":(literal)file"], true),
            (["hash-object", "--no-filters", "--", "file"], true),
            (["hash-object", "-w", "--stdin"], false),
            (["apply", "--cached", "-"], false),
            (["config", "--local", "user.name", "Test"], false),
            (["unknown-command"], false),
        ]

        for option in ["--literal-pathspecs", "--no-literal-pathspecs"] {
            let prefix = ["-c", "core.quotepath=false", option, "-C", "directory"]

            for (arguments, readOnly) in cases {
                #expect(GitCommand.command(in: prefix + arguments) == arguments.first, "\(option)")
                #expect(GitCommand.isReadOnly(prefix + arguments) == readOnly, "\(option) \(arguments)")
            }

            #expect(GitCommand.command(in: [option]) == nil, "\(option)")
            #expect(!GitCommand.isReadOnly([option]), "\(option)")
            #expect(!GitCommand.isReadOnly([option, "-C"]), "\(option)")
        }
    }
}
