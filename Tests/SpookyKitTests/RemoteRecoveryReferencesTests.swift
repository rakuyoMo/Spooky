import Foundation
import Testing

@testable import SpookyMacAdapters

/// 断线后的核对读取远端跟踪分支，用来判断中断的获取或推送是否已经改动了它们。
struct RemoteRecoveryReferencesTests {
    /// 每行是引用名、NUL、对象标识；哈希长度随仓库而定，引用名可含中文与特殊字符。
    @Test("远端跟踪分支的解析")
    func parsing() throws {
        let sha1 = String(repeating: "a", count: 40)
        let sha256 = String(repeating: "b", count: 64)
        let output = "refs/remotes/origin/main\u{0}\(sha1)\nrefs/remotes/备份/功能-'$x'\u{0}\(sha256)\n"

        #expect(
            try RemoteRecoverySnapshot.parseReferences(Data(output.utf8)) == [
                "refs/remotes/origin/main": sha1,
                "refs/remotes/备份/功能-'$x'": sha256,
            ]
        )

        #expect(try RemoteRecoverySnapshot.parseReferences(Data()).isEmpty)

        #expect(throws: RepositoryReadError.self) {
            try RemoteRecoverySnapshot.parseReferences(Data("refs/remotes/origin/main \(sha1)\n".utf8))
        }

        #expect(throws: RepositoryReadError.self) {
            try RemoteRecoverySnapshot.parseReferences(Data("refs/remotes/origin/main\u{0}HEAD\n".utf8))
        }
    }

}
