import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RemoteAddressTests

/// 远端地址的主机解析，以及自动获取按 skipFetchAll 与主机挑选远端。
struct RemoteAddressTests {
    /// URL 与 scp 写法取出主机，可带用户名、端口与方括号里的 IPv6；本机路径、`file://`、未知协议与 `<传输>::` 写不出主机。
    @Test(
        "主机解析",
        arguments: [
            ("https://user:secret@github.com:8443/a/b.git", "github.com"),
            ("ssh://git@[2001:db8::1]:22/repo.git", "2001:db8::1"),
            ("git://Host.example/repo", "Host.example"),
            ("git@github.com:a/b.git", "github.com"),
            ("[git@host.example:2222]:repo.git", "host.example"),
            ("[::1]:repo.git", "::1"),
            ("file:///srv/repo.git", nil),
            ("/srv/repo.git", nil),
            ("./dir:name/repo.git", nil),
            ("../repo.git", nil),
            ("C:\\Users\\runner\\repo.git", nil),
            ("c:/Users/runner/repo.git", nil),
            (".\\dir:name\\repo.git", nil),
            ("\\\\server\\share\\dir:name\\repo.git", nil),
            ("foo://host/repo.git", nil),
            ("ext::ssh -p 22 host %S repo", nil),
            (":repo.git", nil),
        ] as [(String, String?)]
    )
    func host(url: String, host: String?) {
        #expect(RemoteAddress.host(in: url) == host)
    }

}
