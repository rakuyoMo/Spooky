import Foundation
import Synchronization
import Testing

@testable import SpookyMacAdapters

// MARK: - RemoteCommitSigningTests

/// 服务器提交在 B 上签名，口令经主连接的中继回到 A；仅在显式启用时访问测试专用仓库。
@Suite(.serialized, .enabled(if: ProcessInfo.processInfo.environment["SPOOKY_REMOTE_TESTS"] == "1"))
struct RemoteCommitSigningTests {
    /// B 上的 ssh-keygen 解锁签名私钥时询问一次签名口令；找不到签名程序时保留 B 上的原始错误。
    @Test("服务器 SSH 签名与签名失败")
    func sshSigning() async throws {
        let fixture = try await RemoteFixture.create()
        let remote = fixture.connection()
        let kinds = Mutex<[RemoteCallbackRequest.Kind]>([])
        await remote.setCallbackHandler { request in
            kinds.withLock { $0.append(request.kind) }
            return "远端 pw"
        }

        do {
            let key = fixture.root + "/签名 key"
            _ = try await RemoteFixture.raw(["ssh-keygen", "-q", "-t", "ed25519", "-N", "远端 pw", "-f", key])

            let location = try await remote.open().location
            let runner = GitRunner(location: location, remote: remote)
            let service = WorkingCopyOperations(runner: runner)
            let files = RepositoryFiles(runner: runner)

            for (name, value) in [
                ("gpg.format", "ssh"),
                ("user.signingkey", key + ".pub"),
                ("commit.gpgsign", "true"),
            ] {
                _ = try await runner.run(["config", "--local", name, value])
            }

            try await files.write(Data("signed\n".utf8), to: fixture.repository + "/a.txt")
            try await service.stageAll(staged: true)
            try await service.commit(subject: "服务器签名", body: "")

            let head = String(decoding: try await runner.run(["cat-file", "-p", "HEAD"]), as: UTF8.self)
            let asked = kinds.withLock { $0 }
            #expect(head.contains("BEGIN SSH SIGNATURE"))
            #expect(asked == [.signing])

            // B 的非交互 PATH 里找不到签名程序时，签名失败保留 B 上的报错
            _ = try await runner.run(["config", "--local", "gpg.format", "openpgp"])
            _ = try await runner.run(["config", "--local", "gpg.program", "/nonexistent/gpg"])
            try await files.write(Data("again\n".utf8), to: fixture.repository + "/a.txt")
            try await service.stageAll(staged: true)

            let error = try await #require(throws: GitError.self) {
                try await service.commit(subject: "无法签名", body: "")
            }
            #expect(error.category == .signingFailed)
            #expect(String(decoding: error.result.standardError, as: UTF8.self).contains("cannot exec"))

            await remote.close()
            try await fixture.remove()
        } catch {
            if let git = error as? GitError { Issue.record(Comment(rawValue: git.message)) }
            await remote.close()
            try await fixture.remove()
            throw error
        }
    }

    /// 在隔离的本机与远端 `GNUPGHOME` 中新建 GPG 密钥、导入服务器并写入信任度，随后在服务器完成提交签名与验签（`G`）。
    @Test("服务器 GPG 密钥导入、信任度配置与提交验签")
    func remoteGPGKeyImportAndSigning() async throws {
        guard case .available(let localGPGExecutable, _) = await SigningKeys.resolveLocalGPG() else {
            return
        }

        let (localDir, localWrapper) = try Self.makeIsolatedLocalGPGWrapper(executable: localGPGExecutable)
        defer { try? FileManager.default.removeItem(at: localDir) }

        let fixture = try await RemoteFixture.create()
        let remote = fixture.connection()
        let passphrase = "remote-gpg-pass"

        await remote.setCallbackHandler { _ in passphrase }

        do {
            let remoteGNUPGHome = fixture.root + "/gnupg"
            let remoteWrapper = fixture.root + "/remote-gpg"

            _ = try await RemoteFixture.raw([
                "sh",
                "-c",
                "mkdir -m 700 -p \(GitRunner.shellQuoted(remoteGNUPGHome)) && "
                    + "printf '#!/bin/sh\\nexport GNUPGHOME=%s\\nexec gpg \"$@\"\\n' "
                    + "\(GitRunner.shellQuoted(remoteGNUPGHome)) > \(GitRunner.shellQuoted(remoteWrapper)) && "
                    + "chmod 755 \(GitRunner.shellQuoted(remoteWrapper))",
            ])

            let location = try await remote.open().location
            let runner = GitRunner(location: location, remote: remote)
            let service = WorkingCopyOperations(runner: runner)
            let files = RepositoryFiles(runner: runner)

            _ = try await runner.run(["config", "--local", "gpg.program", remoteWrapper])

            let remoteVersion = try await SigningKeys.checkRemoteGPG(runner: runner)
            #expect(remoteVersion >= GnuPGVersion.minimum)

            let created = try await SigningKeys.createLocalGPGKey(
                CreateGPGKeyRequest(
                    name: "Spooky Remote Test",
                    email: "remote-gpg@example.invalid",
                    passphrase: passphrase,
                    algorithm: .ed25519,
                    expiration: .oneYear
                ),
                configuredProgram: localWrapper.path,
                searchPaths: []
            )

            try await SigningKeys.importLocalGPGKeyToRemote(
                runner: runner,
                fingerprint: created.fingerprint,
                passphrase: passphrase,
                configuredLocalProgram: localWrapper.path,
                searchPaths: []
            )

            for (name, value) in [
                ("gpg.format", "openpgp"),
                ("user.signingkey", created.value),
                ("commit.gpgsign", "true"),
            ] {
                _ = try await runner.run(["config", "--local", name, value])
            }

            try await files.write(Data("gpg-signed\n".utf8), to: fixture.repository + "/signed.txt")
            try await service.stageAll(staged: true)
            try await service.commit(subject: "服务器 GPG 签名", body: "")

            let verify = String(
                decoding: try await runner.run(["log", "-1", "--format=%G?"]),
                as: UTF8.self
            ).trimmingCharacters(in: .whitespacesAndNewlines)

            #expect(verify == "G")

            await remote.close()
            try await fixture.remove()
        } catch {
            if let git = error as? GitError { Issue.record(Comment(rawValue: git.message)) }
            await remote.close()
            try await fixture.remove()
            throw error
        }
    }
}

// MARK: - Helpers

extension RemoteCommitSigningTests {
    /// 创建隔离于宿主 `~/.gnupg` 的临时本机 `gpg` 包装脚本。
    private static func makeIsolatedLocalGPGWrapper(executable: String) throws -> (directory: URL, wrapper: URL) {
        let localDir = FileManager.default.temporaryDirectory
            .appending(path: "spooky-remote-gpg-" + UUID().uuidString)
        let localGNUPGHome = localDir.appending(path: "gnupg")

        try FileManager.default.createDirectory(at: localGNUPGHome, withIntermediateDirectories: true)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: localGNUPGHome.path)

        let localWrapper = localDir.appending(path: "local-gpg")
        let script = """
            #!/bin/sh
            export GNUPGHOME=\(GitRunner.shellQuoted(localGNUPGHome.path))
            exec \(GitRunner.shellQuoted(executable)) "$@"
            """

        try Data(script.utf8).write(to: localWrapper)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: localWrapper.path)

        return (localDir, localWrapper)
    }
}
