import Foundation
import Testing

import SpookyMacAdapters

/// 仓库身份的持久化可区分 Windows 盘符、SSH 主机与 Linux 字节路径。
struct RepositoryLocationTests {
    /// 新位置以 kind 编码，旧版枚举、单字符串和单字符 SSH 别名仍按来源还原。
    @Test("位置的结构化编码与旧记录兼容")
    func coding() throws {
        let absolute = #"C:\Project\Repo"#
        let local = RepositoryLocation.local(path: absolute)
        let remote = RepositoryLocation.remote(host: "company", path: #"/srv/Repo\name"#)
        let encoder = JSONEncoder()
        let decoder = JSONDecoder()

        for location in [local, remote] {
            let encoded = try encoder.encode(location)
            let object = try #require(JSONSerialization.jsonObject(with: encoded) as? [String: String])

            #expect(object["kind"] == (location.host == nil ? "local" : "remote"))
            #expect(object["path"] == location.path)
            #expect(try decoder.decode(RepositoryLocation.self, from: encoded) == location)
        }

        #expect(RepositoryLocation(displayPath: absolute) == local)
        #expect(RepositoryLocation(displayPath: "C:/Project/Repo") == .local(path: "C:/Project/Repo"))
        #expect(RepositoryLocation(displayPath: "c:/repo", legacyPOSIX: true) == .remote(host: "c", path: "/repo"))
        #expect(
            try decoder.decode(RepositoryLocation.self, from: Data(#"{"remote":{"host":"c","path":"/repo"}}"#.utf8))
                == .remote(host: "c", path: "/repo")
        )
        #expect(
            try decoder.decode(RepositoryLocation.self, from: Data(#""company:/repo""#.utf8))
                == .remote(host: "company", path: "/repo")
        )

        #expect(remote.name == #"company:Repo\name"#)
        #expect(RemotePosixPath(#"/srv/Repo\name"#).appending("a").value == #"/srv/Repo\name/a"#)
    }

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
