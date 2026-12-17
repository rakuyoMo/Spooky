import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - SignatureVerificationTests

/// 签名领域计算属性、FFI 往返校验与 `RepositoryReadError.invalidQuery` 错误映射测试。
struct SignatureVerificationTests {
    /// 验证 `CommitSignature` 的 `isSSH`、`shortKeyID`、`name`、`email` 计算属性，
    /// 以及 `CommitSignature.parse` 的基本往返与错误映射。
    @Test("CommitSignature 计算属性与 parse 错误映射")
    func computedPropertiesAndParse() throws {
        let hash = String(repeating: "b", count: 40)
        let record = "\(hash)\0G\0Name <mail@example.invalid>\0KEY\0PRIMARY0FDC76241\0SUBKEY00\0"
        let pgp = try #require(try CommitSignature.parse(Data(record.utf8))[hash])

        #expect(!pgp.isSSH)
        #expect(pgp.shortKeyID == "FDC76241")
        #expect(pgp.name == "Name")
        #expect(pgp.email == "mail@example.invalid")

        // 缺少主密钥指纹时不回退为密钥 ID。
        #expect(CommitSignature(status: .cannotCheck, key: "ABCDEF0123456789").shortKeyID == nil)

        // SSH 签名从 SHA-256 指纹取短标识，且不拆出姓名与邮箱。
        let ssh = CommitSignature(
            status: .good,
            signer: "spooky@example.invalid",
            key: "SHA256:1234567890ABCDEF",
            fingerprint: "SHA256:1234567890ABCDEF"
        )

        #expect(ssh.isSSH)
        #expect(ssh.shortKeyID == "90ABCDEF")
        #expect(ssh.name == nil)
        #expect(ssh.email == nil)

        #expect(throws: RepositoryReadError.self) {
            try CommitSignature.parse(Data("\(hash)\0G\0".utf8))
        }
    }

    /// 验证 `RepositoryHistory.signatures(of:)` 与 `RepositoryReferences.signature(ofTag:)` 的 FFI 往返，
    /// 以及非提交哈希或非标签引用触发的 `RepositoryReadError.invalidQuery` 映射。
    @Test("签名校验 FFI 往返与 invalidQuery 错误映射")
    func ffiRoundTrip() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        try await fixture.initialize()

        let keys = try Self.keyDirectory()
        defer { try? FileManager.default.removeItem(at: keys) }

        let key = try await Self.makeKey(in: keys, name: "trusted key")
        let signers = keys.appending(path: "allowed signers")
        let publicKey = String(decoding: try Data(contentsOf: key.appendingPathExtension("pub")), as: UTF8.self)

        try Data(("spooky@example.invalid " + publicKey).utf8).write(to: signers)

        let runner = fixture.runner

        for (name, value) in [
            ("gpg.format", "ssh"),
            ("user.signingkey", key.path),
            ("gpg.ssh.allowedSignersFile", signers.path),
        ] {
            _ = try await runner.run(["config", "--local", name, value])
        }

        let signed = try await Self.commit(fixture, message: "signed", sign: true)
        let unsigned = try await Self.commit(fixture, message: "unsigned", sign: false)

        _ = try await runner.run(["tag", "-s", "-m", "good", "v1.0", signed])
        _ = try await runner.run(["tag", "light", unsigned])

        let history = RepositoryHistory(runner: runner)
        let references = RepositoryReferences(runner: runner)
        let signatures = try await history.signatures(of: [signed, unsigned])

        #expect(signatures[signed]?.status == .good)
        #expect(signatures[signed]?.isSSH ?? false)
        #expect(signatures[unsigned]?.status == SignatureStatus.unsigned)

        let signedTag = try await references.signature(ofTag: "refs/tags/v1.0")
        let lightTag = try await references.signature(ofTag: "refs/tags/light")

        #expect(signedTag.status == .good)
        #expect(lightTag.status == SignatureStatus.unsigned)

        // 非提交哈希与非标签引用均映射为 `RepositoryReadError.invalidQuery`。
        await #expect(throws: RepositoryReadError.invalidQuery) {
            try await history.signatures(of: ["HEAD"])
        }

        await #expect(throws: RepositoryReadError.invalidQuery) {
            try await references.signature(ofTag: "refs/heads/main")
        }
    }
}

// MARK: - Helpers

extension SignatureVerificationTests {
    /// 私钥临时目录，权限为 `0700`。
    private static func keyDirectory() throws -> URL {
        let directory = URL(fileURLWithPath: "/tmp/spooky-verify-test-" + UUID().uuidString.prefix(8).lowercased())

        try FileManager.default.createDirectory(
            at: directory,
            withIntermediateDirectories: false,
            attributes: [.posixPermissions: 0o700]
        )

        return directory
    }

    /// 生成无口令的 ed25519 密钥并返回私钥路径。
    private static func makeKey(in directory: URL, name: String) async throws -> URL {
        let key = directory.appending(path: name)

        _ = try await CommandExecutor.execute(
            executable: "/usr/bin/ssh-keygen",
            processArguments: ["-q", "-t", "ed25519", "-N", "", "-C", name, "-f", key.path],
            arguments: ["ssh-keygen"]
        )

        return key
    }

    /// 创建一个空提交并返回其哈希。
    private static func commit(
        _ fixture: TemporaryRepository,
        message: String,
        sign: Bool
    ) async throws -> String {
        _ = try await fixture.runner.run([
            "commit", "-q", "--allow-empty", sign ? "-S" : "--no-gpg-sign", "-m", message,
        ])

        return try await RepositoryReferences(runner: fixture.runner).resolve("HEAD")
    }
}
