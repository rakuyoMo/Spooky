import Foundation
import Testing

import SpookyDomain
@testable import Spooky

// MARK: - HelpTests

/// Help 与崩溃报告：离开这台 Mac 的文字都经脱敏；崩溃报告只取新的 Spooky 报告并写成摘要；更新说明按行渲染。
@MainActor
struct HelpTests {
    /// 主目录、用户名、邮箱、地址里的账号口令、令牌与 IP 地址都换成占位文字，版本号不受影响。
    @Test("诊断文字的脱敏")
    func redaction() {
        let text = """
            /Users/alice/Projects/app 打开失败；/Users/bob/x
            linux:/home/bob/x windows:C:\\Users\\bob\\x
            git@github.com:me/app.git https://alice:s3cret@example.invalid/a.git
            token ghp_ABCDEFGHIJKLMNOPQRSTUVWXYZ0123 from 192.168.1.20, Git 2.41.0, alice wrote it
            """

        let redacted = DiagnosticRedactor.redact(text, home: "/Users/alice", userName: "alice")

        #expect(redacted.contains("~/Projects/app"))
        #expect(redacted.contains("/Users/<user>/x"))
        #expect(redacted.contains("/home/<user>/x"))
        #expect(redacted.contains(#"C:\Users\<user>\x"#))
        #expect(redacted.contains("<email>:me/app.git"))
        #expect(redacted.contains("https://<credentials>@example.invalid"))
        #expect(redacted.contains("token <token>"))
        #expect(redacted.contains("<ip>"))
        #expect(redacted.contains("Git 2.41.0"))
        #expect(redacted.contains("<user> wrote it"))
        #expect(!redacted.contains("alice"))
        #expect(!redacted.contains("s3cret"))
    }

}
