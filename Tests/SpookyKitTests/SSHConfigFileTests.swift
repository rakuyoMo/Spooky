import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - SSHConfigFileTests

/// SSH 配置文件 Swift 薄桥接与本机 OpenSSH 集成测试：验证 FFI 增删改、字段校验、脱敏文件读写及 `/usr/bin/ssh -G` 兼容性。
struct SSHConfigFileTests {
    /// 通过 Swift 桥接执行 CRUD 与字段校验往返，确认列表、查重、原地修改、删除与非法字段映射均准确无损。
    @Test("薄桥接 CRUD 与字段校验往返")
    func bridgeCrudAndValidationRoundTrip() {
        var file = SSHConfigFile(text: """
            Host work
                HostName 10.0.0.8
                User alex
                Port 2222
                IdentityFile "~/.ssh/work key"

            Host shared second
                User shared

            # 说明
            Host *
                User fallback
            """)

        #expect(file.aliases == [
            SSHHostAlias(
                alias: "work",
                hostName: "10.0.0.8",
                user: "alex",
                port: "2222",
                identityFile: "~/.ssh/work key"
            ),
        ])

        #expect(file.containsHost(named: "second"))
        #expect(!file.containsHost(named: "work", except: 0))

        let added = file.add(SSHHostAlias(alias: "office", hostName: "10.0.0.9"))

        #expect(added == 1)
        #expect(file.aliases.map(\.alias) == ["work", "office"])

        file.replace(at: added, with: SSHHostAlias(alias: "office", hostName: "10.0.0.10", port: "2200"))

        #expect(file.aliases[added].port == "2200")

        file.remove(at: 0)

        #expect(file.aliases.map(\.alias) == ["office"])

        #expect(SSHHostAlias(alias: "driftwood-server", port: "22").invalidField == nil)
        #expect(SSHHostAlias(alias: "-oProxyCommand").invalidField == .alias)
        #expect(SSHHostAlias(alias: "host", hostName: "exam ple.com").invalidField == .hostName)
        #expect(SSHHostAlias(alias: "host", user: "al\tex").invalidField == .user)
        #expect(SSHHostAlias(alias: "host", port: "65536").invalidField == .port)
        #expect(SSHHostAlias(alias: "host", identityFile: "~/key\nHost *").invalidField == .identityFile)
    }

    /// 验证桥接层读写行为：文件不存在返回空配置、非 UTF-8 抛出脱敏 ``CocoaError``、经符号链接写出保留目标权限位。
    @Test("文件读写、非 UTF-8 错误映射与符号链接权限保留")
    func fileIoAndSymlinkPermissions() throws {
        let directory = try Self.temporaryDirectory()

        defer { try? FileManager.default.removeItem(at: directory) }

        let missing = directory.appending(path: "missing")

        #expect(try SSHConfigFile(contentsOf: missing) == SSHConfigFile())

        let badUTF8 = directory.appending(path: "bad-utf8")
        try Data([0xFF, 0xFE]).write(to: badUTF8)

        do {
            _ = try SSHConfigFile(contentsOf: badUTF8)
            Issue.record("非 UTF-8 文件应当抛出 CocoaError")
        } catch let error as CocoaError {
            #expect(error.code == .fileReadInapplicableStringEncoding)
        }

        let target = directory.appending(path: "real-config")
        try "Host old\n".write(to: target, atomically: true, encoding: .utf8)
        try FileManager.default.setAttributes([.posixPermissions: 0o640], ofItemAtPath: target.path)

        let link = directory.appending(path: "config-link")
        try FileManager.default.createSymbolicLink(at: link, withDestinationURL: target)

        let updated = SSHConfigFile(text: "Host updated\n    User alice\n")
        try updated.write(to: link)

        let linkAttributes = try FileManager.default.attributesOfItem(atPath: link.path)
        let targetAttributes = try FileManager.default.attributesOfItem(atPath: target.path)

        #expect(linkAttributes[.type] as? FileAttributeType == .typeSymbolicLink)
        #expect(targetAttributes[.posixPermissions] as? Int == 0o640)
        #expect(try SSHConfigFile(contentsOf: link) == updated)
    }

    /// 添加再修改之后的文件交给本机的 `ssh -G` 解析：改过的别名读出的就是填的值，后面的通配符段盖不过它、只补上它没写的选项；
    /// 别的主机的选项照旧。
    @Test("写出的配置由 OpenSSH 读回")
    func readableByOpenSSH() throws {
        let directory = try Self.temporaryDirectory()

        defer { try? FileManager.default.removeItem(at: directory) }

        let url = directory.appending(path: "config")
        var file = SSHConfigFile(
            text: "Host old\n    HostName = old.example.com # 旧\n\nHost *\n    User fallback\n    ServerAliveInterval 30\n"
        )

        let added = file.add(SSHHostAlias(alias: "driftwood-server", hostName: "203.0.113.10", user: "alex"))

        file.replace(
            at: added,
            with: SSHHostAlias(
                alias: "driftwood-server",
                hostName: "203.0.113.11",
                user: "alex",
                port: "2222",
                identityFile: "~/Library/Application Support/k\"e\\y"
            )
        )

        file.replace(at: 0, with: SSHHostAlias(alias: "renamed", hostName: "new.example.com"))
        try file.write(to: url)

        let server = try Self.effectiveOptions(of: "driftwood-server", in: url)

        #expect(server["hostname"] == ["203.0.113.11"])
        #expect(server["user"] == ["alex"])
        #expect(server["port"] == ["2222"])
        #expect(server["identityfile"] == ["~/Library/Application Support/k\"e\\y"])
        #expect(server["serveraliveinterval"] == ["30"])

        let renamed = try Self.effectiveOptions(of: "renamed", in: url)

        #expect(renamed["hostname"] == ["new.example.com"])
        #expect(renamed["user"] == ["fallback"])
        #expect(try Self.effectiveOptions(of: "old", in: url)["hostname"] == ["old"])
    }
}

// MARK: - Helpers

extension SSHConfigFileTests {
    /// 新建一个临时目录，调用方负责删除。
    private static func temporaryDirectory() throws -> URL {
        let directory = FileManager.default.temporaryDirectory
            .appending(path: "com.rakuyo.spooky.tests.ssh-config." + UUID().uuidString)

        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)

        return directory.resolvingSymlinksInPath()
    }

    /// 用本机的 OpenSSH 解析配置文件，取出这个主机生效的选项：小写的关键字到它的各个值。
    ///
    /// `ssh -G` 只解析配置、不连接；给了 `-F` 时不读系统与用户的配置。
    private static func effectiveOptions(of host: String, in config: URL) throws -> [String: [String]] {
        let process = Process()
        let output = Pipe()

        process.executableURL = URL(fileURLWithPath: "/usr/bin/ssh")
        process.arguments = ["-F", config.path, "-G", host]
        process.standardOutput = output
        process.standardError = Pipe()

        try process.run()

        let data = output.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()

        try #require(process.terminationStatus == 0)

        var options: [String: [String]] = [:]

        for line in String(decoding: data, as: UTF8.self).split(separator: "\n") {
            let parts = line.split(separator: " ", maxSplits: 1)

            options[String(parts[0]), default: []].append(parts.count > 1 ? String(parts[1]) : "")
        }

        return options
    }
}
