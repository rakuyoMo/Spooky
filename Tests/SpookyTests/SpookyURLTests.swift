import Foundation
import SpookyMacAdapters
import Testing

@testable import Spooky

// MARK: - SpookyURLTests

/// App 接收的链接：打开本机或服务器仓库与视图、克隆，以及无效或不可信的链接只得到 nil。
struct SpookyURLTests {
    /// 解析一个链接。
    private static func parse(_ text: String) throws -> SpookyURL? {
        SpookyURL(try #require(URL(string: text)))
    }

    /// 位置不是绝对路径、主机别名像选项、视图不认识、地址像选项、网址不在 github.com 或不是仓库主页时都无效。
    @Test("无效或不可信的链接")
    func rejectedLinks() throws {
        let rejected = [
            "spooky://open",
            "spooky://open?repository=relative/path",
            "spooky://open?repository=-oProxyCommand=x:/srv/app",
            "spooky://open?repository=/tmp/app&view=nothing",
            "spooky://delete?repository=/tmp/app",
            "spooky://clone",
            "spooky://clone?url=--upload-pack=touch%20/tmp/x",
            "x-github-client://openRepo/https://example.com/rakuyoMo/Spooky",
            "x-github-client://openRepo/http://github.com/rakuyoMo/Spooky",
            "x-github-client://openRepo/https://github.com/rakuyoMo/Spooky/tree/main",
            "x-github-client://openRepo/https://github.com/-x/Spooky",
            "https://github.com/rakuyoMo/Spooky",
        ]

        for link in rejected {
            #expect(try Self.parse(link) == nil, "应拒绝：\(link)")
        }
    }
}
