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

        for value in [
            "0a1b2c3d4e5f60718293a4b50123456789abcdef",
            "0x89ABCDEF",
            "0123456789ABCDEF!",
            "\n0123456789ABCDEF\r\n",
        ] {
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

// MARK: - GPG Key Creation Bridge Tests

extension SigningKeysTests {
    /// 核对 `SigningKeys.resolveLocalGPG`、`SigningKeys.local(configuredProgram:)` 与
    /// `SigningKeys.effectiveGPGProgram` 的全链路桥接。
    @Test("resolveLocalGPG、configuredProgram 与 effectiveGPGProgram 桥接")
    func resolveLocalGPGAndEffectiveProgram() async throws {
        let directory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-gpg-resolve-" + UUID().uuidString)

        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }

        let oldDir = directory.appending(path: "old")
        let modernDir = directory.appending(path: "modern")
        let customDir = directory.appending(path: "custom")

        try FileManager.default.createDirectory(at: oldDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: modernDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: customDir, withIntermediateDirectories: true)

        let oldGPG = try Self.writeMockGPG(at: oldDir.appending(path: "gpg"), version: "2.0.30", keyUID: nil)
        let modernGPG2 = try Self.writeMockGPG(
            at: modernDir.appending(path: "gpg2"),
            version: "2.4.5",
            keyUID: "GPG2 User <gpg2@example.invalid>"
        )
        let customGPG = try Self.writeMockGPG(
            at: customDir.appending(path: "my-gpg"),
            version: "2.4.8",
            keyUID: "Custom User <custom@example.invalid>"
        )

        // 未配置时跳过过旧的 gpg，继续命中搜索路径中的 gpg2；仅有过旧版本或路径为空时返回对应不可用状态。
        let autoResolved = await SigningKeys.resolveLocalGPG(
            configuredProgram: nil,
            searchPaths: [oldDir.path, modernDir.path]
        )

        #expect(
            autoResolved == .available(program: modernGPG2.path, version: GnuPGVersion(major: 2, minor: 4, patch: 5))
        )
        #expect(autoResolved.isAvailable)

        let outdatedOnly = await SigningKeys.resolveLocalGPG(configuredProgram: nil, searchPaths: [oldDir.path])

        #expect(outdatedOnly == .outdated(program: oldGPG.path, version: GnuPGVersion(major: 2, minor: 0, patch: 30)))
        #expect(!outdatedOnly.isAvailable)
        #expect(await SigningKeys.resolveLocalGPG(configuredProgram: nil, searchPaths: []) == .notFound)

        // 显式配置的过旧或无效程序直接报错，不回退到搜索路径。
        let configuredOutdated = await SigningKeys.resolveLocalGPG(
            configuredProgram: oldGPG.path,
            searchPaths: [modernDir.path]
        )

        #expect(
            configuredOutdated
                == .outdated(program: oldGPG.path, version: GnuPGVersion(major: 2, minor: 0, patch: 30))
        )

        let missingPath = directory.appending(path: "no-such-gpg").path
        let configuredInvalid = await SigningKeys.resolveLocalGPG(
            configuredProgram: missingPath,
            searchPaths: [modernDir.path]
        )

        #expect(configuredInvalid == .invalidConfiguredProgram(program: missingPath))

        // `SigningKeys.local` 优先使用显式配置的 `configuredProgram`，未配置时回退 `gpg2`。
        let missingSSHAdd = directory.appending(path: "missing-ssh-add").path
        let customKeys = await SigningKeys.local(
            configuredProgram: customGPG.path,
            gpgSearchPaths: [modernDir.path],
            sshAddExecutable: missingSSHAdd
        )

        #expect(customKeys.map(\.signer) == ["Custom User <custom@example.invalid>"])

        let fallbackKeys = await SigningKeys.local(
            configuredProgram: nil,
            gpgSearchPaths: [oldDir.path, modernDir.path],
            sshAddExecutable: missingSSHAdd
        )

        #expect(fallbackKeys.map(\.signer) == ["GPG2 User <gpg2@example.invalid>"])

        let invalidConfiguredKeys = await SigningKeys.local(
            configuredProgram: missingPath,
            gpgSearchPaths: [modernDir.path],
            sshAddExecutable: missingSSHAdd
        )

        #expect(invalidConfiguredKeys.isEmpty)

        // `effectiveGPGProgram` 在隔离仓库内按本地覆盖读取 `gpg.program`。
        try await Self.verifyEffectiveGPGProgram(in: directory, customGPG: customGPG.path)

        // `expandedPath` 裁剪包含换行与回车在内的首尾空白，并正确展开 `~` / `~/` 前缀。
        #expect(SigningKeys.expandedPath("\n~/bin/gpg", home: "/Users/test") == "/Users/test/bin/gpg")
        #expect(SigningKeys.expandedPath("\r\n~\n", home: "/Users/test") == "/Users/test")
        #expect(SigningKeys.expandedPath("\n\r \t", home: "/Users/test") == nil)
    }

    /// 用隔离的模拟 `gpg` 脚本验证 `SigningKeys.createLocalGPGKey` 的无口令、有口令批处理管道。
    @Test("createLocalGPGKey 批处理管道与参数隔离")
    func createLocalGPGKeyBatchPipeline() async throws {
        let directory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-gpg-create-" + UUID().uuidString)

        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }

        let captureStdin = directory.appending(path: "stdin.txt")
        let captureArgs = directory.appending(path: "args.txt")
        let fingerprint = "11223344556677889900AABBCCDDEEFF00112233"
        let mockGPG = try Self.writeCreateMockGPG(
            at: directory.appending(path: "gpg"),
            captureStdin: captureStdin,
            captureArgs: captureArgs,
            fingerprint: fingerprint
        )

        // 1. 无口令 RSA 4096 永不过期。
        let rsaKey = try await SigningKeys.createLocalGPGKey(
            CreateGPGKeyRequest(
                name: "  测试用户  ",
                email: "test@example.invalid",
                passphrase: "",
                algorithm: .rsa4096,
                expiration: .never
            ),
            configuredProgram: mockGPG.path,
            searchPaths: []
        )

        #expect(rsaKey.format == .openpgp)
        #expect(rsaKey.fingerprint == fingerprint)
        #expect(rsaKey.value == fingerprint)

        let rsaBatch = try String(contentsOf: captureStdin, encoding: .utf8)

        #expect(rsaBatch.contains("Key-Type: RSA\nKey-Length: 4096\nKey-Usage: sign\n"))
        #expect(rsaBatch.contains("Name-Real: 测试用户\nName-Email: test@example.invalid\nExpire-Date: 0\n"))
        #expect(rsaBatch.contains("%no-protection\n%commit\n"))

        // 2. 有口令 Ed25519 2 年有效期，口令只走 stdin 管道而不出现在参数中。
        let secret = "S3cr3t-Pass!"

        _ = try await SigningKeys.createLocalGPGKey(
            CreateGPGKeyRequest(
                name: "测试用户",
                email: "test@example.invalid",
                passphrase: secret,
                algorithm: .ed25519,
                expiration: .twoYears
            ),
            configuredProgram: mockGPG.path,
            searchPaths: []
        )

        let edBatch = try String(contentsOf: captureStdin, encoding: .utf8)
        let argsText = try String(contentsOf: captureArgs, encoding: .utf8)

        #expect(edBatch.contains("Key-Type: EDDSA\nKey-Curve: ed25519\nKey-Usage: sign\n"))
        #expect(edBatch.contains("Expire-Date: 2y\nPassphrase: \(secret)\n%commit\n"))
        #expect(!argsText.contains(secret))
    }

    /// 验证 `SigningKeys.createLocalGPGKey` 对非法输入与过旧版本的错误映射。
    @Test("createLocalGPGKey 非法输入与过旧版本拦截")
    func createLocalGPGKeyErrors() async throws {
        let directory = FileManager.default.temporaryDirectory
            .appending(path: "spooky-gpg-errors-" + UUID().uuidString)

        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: directory) }

        let outdatedGPG = try Self.writeMockGPG(
            at: directory.appending(path: "old-gpg"),
            version: "2.0.30",
            keyUID: nil
        )

        let badNameError = try await #require(throws: GPGKeyCreationError.self) {
            try await SigningKeys.createLocalGPGKey(
                CreateGPGKeyRequest(name: "Alice\n%commit", email: "alice@example.invalid"),
                configuredProgram: outdatedGPG.path,
                searchPaths: []
            )
        }

        #expect(badNameError == .invalidInput(.invalidNameCharacters))

        let edgeSpaceError = try await #require(throws: GPGKeyCreationError.self) {
            try await SigningKeys.createLocalGPGKey(
                CreateGPGKeyRequest(name: "Alice", email: "alice@example.invalid", passphrase: " secret "),
                configuredProgram: outdatedGPG.path,
                searchPaths: []
            )
        }

        #expect(edgeSpaceError == .invalidInput(.passphraseEdgeWhitespace))

        let outdatedError = try await #require(throws: GPGKeyCreationError.self) {
            try await SigningKeys.createLocalGPGKey(
                CreateGPGKeyRequest(name: "Alice", email: "alice@example.invalid"),
                configuredProgram: outdatedGPG.path,
                searchPaths: []
            )
        }

        #expect(
            outdatedError
                == .localGPGOutdated(
                    program: outdatedGPG.path,
                    version: GnuPGVersion(major: 2, minor: 0, patch: 30)
                )
        )
    }
}

// MARK: - Helpers

extension SigningKeysTests {
    /// 在隔离临时仓库内验证 `SigningKeys.effectiveGPGProgram` 的本地覆盖读取。
    private static func verifyEffectiveGPGProgram(in directory: URL, customGPG: String) async throws {
        let repo = directory.appending(path: "repo")
        try FileManager.default.createDirectory(at: repo, withIntermediateDirectories: true)

        let runner = GitRunner(
            location: .local(path: repo.path),
            environment: .inherit.updating([
                "GIT_CONFIG_GLOBAL": "/dev/null",
                "GIT_CONFIG_SYSTEM": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_PARAMETERS": nil,
                "GIT_CONFIG_COUNT": nil,
            ])
        )

        _ = try await runner.run(["init"])
        #expect(try await SigningKeys.effectiveGPGProgram(runner: runner) == nil)

        _ = try await runner.run(["config", "--local", "gpg.program", customGPG])
        #expect(try await SigningKeys.effectiveGPGProgram(runner: runner) == customGPG)

        let openPGPGPG = directory.appending(path: "openpgp-gpg").path
        _ = try await runner.run(["config", "--local", "gpg.openpgp.program", openPGPGPG])
        #expect(try await SigningKeys.effectiveGPGProgram(runner: runner) == openPGPGPG)

        _ = try await runner.run(["config", "--local", "--unset-all", "gpg.program"])
        _ = try await runner.run(["config", "--local", "gpg.program", customGPG])
        #expect(try await SigningKeys.effectiveGPGProgram(runner: runner) == customGPG)
    }

    /// 写入支持 `--gen-key` 与 `--list-secret-keys` 并记录标准输入与参数的模拟 `gpg` 脚本。
    private static func writeCreateMockGPG(
        at url: URL,
        captureStdin: URL,
        captureArgs: URL,
        fingerprint: String
    ) throws -> URL {
        let script = """
            #!/bin/sh
            if [ "${1:-}" = "--version" ]; then
                printf 'gpg (GnuPG) 2.4.5\\n'
                exit 0
            fi

            for arg in "$@"; do
                if [ "$arg" = "--gen-key" ]; then
                    printf '%s\\n' "$@" > \(GitRunner.shellQuoted(captureArgs.path))
                    cat > \(GitRunner.shellQuoted(captureStdin.path))
                    printf '[GNUPG:] KEY_CREATED P \(fingerprint)\\n'
                    exit 0
                fi

                if [ "$arg" = "--list-secret-keys" ]; then
                    cat <<'EOF'
            sec:u:255:22:CCDDEEFF00112233:1700000000:::u:::scESC:::+:::ed25519:::0:
            fpr:::::::::\(fingerprint):
            uid:u::::1700000000::AAAA::测试用户 <test@example.invalid>::::::::::0:
            EOF
                    exit 0
                fi
            done
            exit 1
            """

        try Data(script.utf8).write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
        return url
    }

    /// 写入仅响应 `--version` 与 `--list-secret-keys` 的隔离模拟 `gpg` 脚本。
    private static func writeMockGPG(at url: URL, version: String, keyUID: String?) throws -> URL {
        let fingerprint = "0A1B2C3D4E5F60718293A4B50123456789ABCDEF"
        let secretListing = keyUID.map { uid in
            """
            cat <<'EOF'
            sec:u:255:22:0123456789ABCDEF:1700000000:::u:::scESC:::+:::ed25519:::0:
            fpr:::::::::\(fingerprint):
            uid:u::::1700000000::BBBB::\(uid)::::::::::0:
            EOF
            """
        } ?? ""

        let script = """
            #!/bin/sh
            if [ "${1:-}" = "--version" ]; then
                printf 'gpg (GnuPG) \(version)\\n'
                exit 0
            fi
            \(secretListing)
            """

        try Data(script.utf8).write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
        return url
    }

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
