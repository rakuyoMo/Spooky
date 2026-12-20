import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - SigningKeysTests

/// 验证 macOS `SigningKeys.searchPaths`、`SigningKeys.local`、`SigningKeys.gnuPGVersion`、
/// `SigningKeys.fingerprint(ofLiteral:)` 与 `SigningKey.matches(_:)`。
struct SigningKeysTests {
    /// 核对 macOS 的 gpg 搜索路径，并用隔离的模拟可执行程序验证 `gnuPGVersion` 与 `local` 的进程往返。
    @Test("macOS searchPaths、gnuPGVersion 与 local 往返")
    func localKeysAndGnuPGVersion() async throws {
        // `searchPaths` 包含主流 Homebrew 与 MacGPG2 安装路径。
        let searchPaths = SigningKeys.searchPaths

        #expect(searchPaths.contains("/opt/homebrew/bin"))
        #expect(searchPaths.contains("/usr/local/bin"))
        #expect(searchPaths.contains("/usr/local/MacGPG2/bin"))

        let directory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-signing-keys-" + UUID().uuidString)

        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }

        let gpg = directory.appending(path: "gpg")
        let sshAdd = directory.appending(path: "ssh-add")
        let sshKey = Self.publicKey()

        let gpgScript = """
            #!/bin/sh
            if [ "${1:-}" = "--version" ]; then
                printf 'gpg (GnuPG) 2.4.5\\n'
                exit 0
            fi
            cat <<'EOF'
            sec:u:255:22:0123456789ABCDEF:1700000000:::u:::scESC:::+:::ed25519:::0:
            fpr:::::::::0A1B2C3D4E5F60718293A4B50123456789ABCDEF:
            uid:u::::1700000000::BBBB::签名 人 <sign@example.invalid>::::::::::0:
            EOF
            """
        let sshAddScript = """
            #!/bin/sh
            printf '%s me@laptop\\n' '\(sshKey)'
            """

        try Data(gpgScript.utf8).write(to: gpg)
        try Data(sshAddScript.utf8).write(to: sshAdd)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: gpg.path)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: sshAdd.path)

        let version = await SigningKeys.gnuPGVersion(gpg.path)

        #expect(version?.major == 2 && version?.minor == 4 && version?.patch == 5)
        #expect(await SigningKeys.gnuPGVersion(directory.appending(path: "missing").path) == nil)

        let keys = await SigningKeys.local(
            gpgSearchPaths: [directory.path],
            sshAddExecutable: sshAdd.path
        )

        #expect(keys.count == 2)
        #expect(keys.first?.format == .openpgp)
        #expect(keys.first?.signer == "签名 人 <sign@example.invalid>")
        #expect(keys.last?.format == .ssh)
        #expect(keys.last?.comment == "me@laptop")
        #expect(keys.last?.value == "key::" + sshKey + " me@laptop")
    }

    /// 核对 `SigningKeys.fingerprint(ofLiteral:)` 与 `SigningKey.matches(_:)` 的匹配规则。
    @Test("SSH 字面指纹计算与配置值匹配")
    func fingerprintAndMatching() throws {
        let literal = Self.publicKey()
        let prefixed = "key::" + literal + " me@laptop"

        let fingerprint = try #require(SigningKeys.fingerprint(ofLiteral: prefixed))

        #expect(fingerprint.hasPrefix("SHA256:"))
        #expect(SigningKeys.fingerprint(ofLiteral: literal) == fingerprint)
        #expect(SigningKeys.fingerprint(ofLiteral: "not-a-key") == nil)

        let openPGP = SigningKey(
            format: .openpgp,
            value: "0A1B2C3D4E5F60718293A4B50123456789ABCDEF",
            fingerprint: "0A1B2C3D4E5F60718293A4B50123456789ABCDEF",
            signer: "签名 人 <sign@example.invalid>",
            comment: nil
        )

        for value in ["0a1b2c3d4e5f60718293a4b50123456789abcdef", "0x89ABCDEF", "0123456789ABCDEF!"] {
            #expect(openPGP.matches(value))
        }

        for value in ["ABCDEF", "sign@example.invalid", "11112222"] {
            #expect(!openPGP.matches(value))
        }

        let ssh = SigningKey(
            format: .ssh,
            value: prefixed,
            fingerprint: fingerprint,
            signer: nil,
            comment: "me@laptop"
        )

        #expect(ssh.matches("key::" + literal + " 别的注释"))
        #expect(ssh.matches(literal))
        #expect(!ssh.matches("key::" + Self.publicKey(seed: 7)))
        #expect(!ssh.matches("~/.ssh/id_ed25519.pub"))
        #expect(!openPGP.matches(prefixed))
    }
}

// MARK: - Helpers

extension SigningKeysTests {
    /// 按 OpenSSH 的线格式拼出一把测试用 ed25519 公钥。
    private static func publicKey(seed: UInt8 = 1) -> String {
        let type = Array("ssh-ed25519".utf8)
        let key = (0 ..< 32).map { UInt8($0) &+ seed }

        func field(_ bytes: [UInt8]) -> [UInt8] {
            withUnsafeBytes(of: UInt32(bytes.count).bigEndian, Array.init) + bytes
        }

        return "ssh-ed25519 " + Data(field(type) + field(key)).base64EncodedString()
    }
}
