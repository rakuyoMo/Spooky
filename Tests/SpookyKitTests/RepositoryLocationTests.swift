import Foundation
import Testing

import SpookyMacAdapters

/// 仓库身份的持久化可区分 Windows 盘符、SSH 主机与 Linux 字节路径。
struct RepositoryLocationTests {

    /// 本机路径根据宿主规则比较，服务器路径始终保留 UTF-8 差异。
    @Test("本机路径比较策略与远端路径字节边界")
    func pathEquivalence() {
        let composed = RepositoryLocation.local(path: "/srv/caf\u{e9}")
        let decomposed = RepositoryLocation.local(path: "/srv/cafe\u{301}")

        #expect(composed.matches(decomposed, localPaths: .canonicalUnicode))
        #expect(!composed.matches(decomposed, localPaths: .utf8))
        #expect(RepositoryLocation.local(path: "C:/Repo").matches(.local(path: "c:/repo"), localPaths: .caseInsensitive))
        #expect(
            !RepositoryLocation.remote(host: "b", path: "/Repo")
                .matches(.remote(host: "b", path: "/repo"), localPaths: .caseInsensitive)
        )
    }
}
