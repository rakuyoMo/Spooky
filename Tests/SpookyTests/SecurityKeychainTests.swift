import Foundation
import SpookyDomain
import Testing

import SpookyMacAdapters
@testable import Spooky

// MARK: - SecurityKeychainTests

/// 钥匙串条目经 `security` 读写：令牌与保存的凭据靠它在 Spooky 更新后照常读出，存错、读错或换错服务名都会让账号失效。
struct SecurityKeychainTests {
    /// 服务名、账户名与内容里的空格、引号、反斜杠、换行与非 ASCII 字符原样存取，内容不因 `security` 的输出格式走样；
    /// 同一条目再存是替换。没有创建者代码的条目是别的程序存的，`security` 不去读它的内容，再存时换掉它。
    /// 名称带换行或命令超出一行上限时不存，原有的内容不变。换服务名只动这个服务名下的条目。
    @Test("存取、替换与删除条目，换服务名")
    func storesItems() throws {
        let temporary = try TemporaryKeychain()
        defer { temporary.remove() }

        let keychain = SecurityKeychain(keychain: temporary.path)
        let service = "com.rakuyo.spooky.tests.https://git.example.com/a b/"
        let account = "账号 “a” \\ \"b\" it's"
        let password = "{\"token\":\"口令 \\\\ \\\"x\\\"\"}\n第二行"

        /// 不经缓存，由另一个实例读钥匙串里实际存下的内容。
        func stored(_ service: String, _ account: String) -> String? {
            SecurityKeychain(keychain: temporary.path).password(service: service, account: account)
        }

        // 没有条目时读不出，删除也不出错
        #expect(keychain.password(service: service, account: account) == nil)
        keychain.removePassword(service: service, account: account)

        // 存取：特殊字符原样读回
        try keychain.setPassword(password, service: service, account: account)

        #expect(keychain.password(service: service, account: account) == password)
        #expect(stored(service, account) == password)

        // 再存是替换，别的账户名不受影响
        try keychain.setPassword("first", service: service, account: "other")
        try keychain.setPassword("renewed", service: service, account: account)

        #expect(stored(service, account) == "renewed")
        #expect(stored(service, "other") == "first")

        // 不能存的条目：名称带换行，或命令超出一行的上限；原有的内容不变
        #expect(throws: KeychainError.unsupportedItem) {
            try keychain.setPassword("x", service: service, account: "a\nb")
        }

        #expect(throws: KeychainError.unsupportedItem) {
            try keychain.setPassword(String(repeating: "x", count: 4096), service: service, account: account)
        }

        #expect(keychain.password(service: service, account: account) == "renewed")
        #expect(stored(service, account) == "renewed")

        // 没有创建者代码的条目：内容不经 `security` 读，再存时换掉
        try temporary.run(["add-generic-password", "-s", service, "-a", "foreign", "-w", "raw", temporary.path])

        #expect(keychain.password(service: service, account: "foreign") == nil)

        try keychain.setPassword("replaced", service: service, account: "foreign")

        #expect(stored(service, "foreign") == "replaced")

        // 删除：只删这一个条目
        keychain.removePassword(service: service, account: "foreign")

        #expect(keychain.password(service: service, account: "foreign") == nil)
        #expect(stored(service, "foreign") == nil)
        #expect(stored(service, "other") == "first")

        // 换服务名：这个服务名下的条目都换过去，账户名不变；别的服务名下的不动
        let renamed = "com.rakuyo.spooky.tests.服务器 “b”"
        let unrelated = service + "c"

        try keychain.setPassword("kept", service: unrelated, account: "other")
        keychain.moveItems(fromService: service, toService: renamed)

        #expect(stored(renamed, account) == "renewed")
        #expect(stored(renamed, "other") == "first")
        #expect(stored(service, account) == nil)
        #expect(stored(service, "other") == nil)
        #expect(keychain.password(service: service, account: account) == nil)
        #expect(stored(unrelated, "other") == "kept")

        // 服务名带非 ASCII 字符时照样认得出，能再换回去
        keychain.moveItems(fromService: renamed, toService: service)

        #expect(stored(service, account) == "renewed")
        #expect(stored(renamed, account) == nil)
    }

    /// `readPassword` 与 `tryRemovePassword` 严格区分条目不存在（返回 `nil` / 成功）与钥匙串非 44 错误（抛 `KeychainError.exit` 且不写负缓存）。
    @Test("readPassword 与 tryRemovePassword 精确区分缺失与钥匙串错误且不污染负缓存")
    func readAndRemoveDistinguishNotFoundFromKeychainErrors() throws {
        let temporary = try TemporaryKeychain()
        defer { temporary.remove() }

        let service = "com.rakuyo.spooky.tests.errors"
        let account = "acct-1"

        // 在测试临时目录中准备非交互 `security` 包装脚本，避免在桌面会话下因锁定钥匙串触发 `SecurityAgent` 弹窗。
        let helperDir = FileManager.default.temporaryDirectory
            .appending(path: "com.rakuyo.spooky.tests.security-wrapper." + UUID().uuidString)
        try FileManager.default.createDirectory(at: helperDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: helperDir) }

        let failReadMarker = helperDir.appending(path: "fail-read")
        let wrapperURL = helperDir.appending(path: "security-wrapper.sh")
        let script = """
            #!/bin/sh
            if [ -f "\(failReadMarker.path)" ]; then
              for arg in "$@"; do
                if [ "$arg" = "-w" ]; then
                  exit 36
                fi
              done
            fi
            exec /usr/bin/security "$@"
            """
        try Data(script.utf8).write(to: wrapperURL)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: wrapperURL.path)

        // 1. 钥匙串正常解锁时，查不存在条目返回 `nil`，删除不存在条目成功不抛错
        let writer = SecurityKeychain(keychain: temporary.path)
        #expect(try writer.readPassword(service: service, account: "absent") == nil)
        try writer.tryRemovePassword(service: service, account: "absent")

        try writer.setPassword("secret-value", service: service, account: account)

        // 2. 读取密文阶段返回非 44 退出码（36）时，必须抛出 `KeychainError.exit(36)` 且绝不写负缓存
        try Data().write(to: failReadMarker)

        let reader = SecurityKeychain(keychain: temporary.path, program: wrapperURL)
        let readError = #expect(throws: KeychainError.self) {
            _ = try reader.readPassword(service: service, account: account)
        }
        #expect(readError == .exit(36))

        // 3. 解除读取故障后，同一 `reader` 实例立刻读回原密码（证明先前错误未写入负缓存）
        try FileManager.default.removeItem(at: failReadMarker)
        #expect(try reader.readPassword(service: service, account: account) == "secret-value")

        // 4. 将钥匙串文件设为不可变后调用真实 `delete-generic-password`，返回非 44 退出码且原条目完好、缓存不被置为不存在
        try FileManager.default.setAttributes([.immutable: true], ofItemAtPath: temporary.path)
        defer { try? FileManager.default.setAttributes([.immutable: false], ofItemAtPath: temporary.path) }

        let removeError = #expect(throws: KeychainError.self) {
            try reader.tryRemovePassword(service: service, account: account)
        }
        guard case .exit(let removeCode)? = removeError else {
            Issue.record("Expected KeychainError.exit on immutable keychain removal, got \(String(describing: removeError))")
            return
        }
        #expect(removeCode != 0 && removeCode != 44)

        // 5. 解除不可变后，同一实例再次读取仍可拿到原值，随后删除成功并确认返回 `nil`
        try FileManager.default.setAttributes([.immutable: false], ofItemAtPath: temporary.path)
        #expect(try reader.readPassword(service: service, account: account) == "secret-value")

        try reader.tryRemovePassword(service: service, account: account)
        #expect(try reader.readPassword(service: service, account: account) == nil)
    }

    /// Audit 3A：查询不存在的条目触发内存负缓存后，另一实例写入该条目并由原实例执行 `moveItems` 时，
    /// 必须绕过过期的负缓存并成功将条目迁移到目标服务名。
    @Test("moveItems 不得因先前负缓存跳过后续新写入条目的迁移")
    func moveItemsMigratesEntryWrittenAfterNegativeCache() throws {
        let temporary = try TemporaryKeychain()
        defer { temporary.remove() }

        let sourceService = "com.rakuyo.spooky.tests.move-neg.source"
        let destService = "com.rakuyo.spooky.tests.move-neg.dest"
        let account = "acct-neg"

        let keychain = SecurityKeychain(keychain: temporary.path)

        // 先读取不存在的条目，填充内存负缓存。
        #expect(keychain.password(service: sourceService, account: account) == nil)

        // 另一实例向隔离临时钥匙串写入该条目。
        let peer = SecurityKeychain(keychain: temporary.path)
        try peer.setPassword("secret-after-neg-cache", service: sourceService, account: account)

        // 原实例执行服务名迁移：必须真实穿透读取并迁移到目标服务名。
        keychain.moveItems(fromService: sourceService, toService: destService)

        let verifier = SecurityKeychain(keychain: temporary.path)
        #expect(
            verifier.password(service: destService, account: account) == "secret-after-neg-cache",
            "moveItems must bypass stale negative cache and migrate item to destination service"
        )
        #expect(
            verifier.password(service: sourceService, account: account) == nil,
            "source service entry must be removed after migration"
        )
    }
}

// MARK: - TemporaryKeychain

/// 测试用的临时钥匙串：建在临时目录里，不进用户的钥匙串搜索列表。
struct TemporaryKeychain {
    /// 钥匙串所在的临时目录。
    private let directory: URL

    /// 钥匙串文件的路径。
    var path: String {
        directory.appending(path: "test.keychain-db").path
    }

    /// 建一个解锁的空钥匙串。
    init(password: String = "") throws {
        directory = FileManager.default.temporaryDirectory
            .appending(path: "com.rakuyo.spooky.tests.keychain." + UUID().uuidString)

        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try run(["create-keychain", "-p", password, path])
    }

    /// 执行一次 `security`；以非零的退出码结束时抛出错误。
    func run(_ arguments: [String]) throws {
        let process = Process()
        process.executableURL = URL(filePath: "/usr/bin/security")
        process.arguments = arguments
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice

        // 等退出不转动 run loop：主线程上别的测试不会插进来
        let exited = DispatchSemaphore(value: 0)
        process.terminationHandler = { _ in exited.signal() }

        try process.run()
        exited.wait()

        guard process.terminationStatus == 0 else {
            throw KeychainError.exit(process.terminationStatus)
        }
    }

    /// 删掉钥匙串与它所在的目录。
    func remove() {
        try? run(["delete-keychain", path])
        try? FileManager.default.removeItem(at: directory)
    }
}
