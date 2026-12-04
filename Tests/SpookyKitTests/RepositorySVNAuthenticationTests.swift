import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - RepositorySVNAuthenticationTests

/// SVN 的真实认证只用回环地址与临时用户配置。
@Suite(.enabled(if: ProcessInfo.processInfo.environment["SPOOKY_SVN_TESTS"] == "1"))
struct RepositorySVNAuthenticationTests {
    /// 无缓存时明确报告认证失败，使用 SVN 客户端缓存的凭据克隆并发布。
    @Test("使用 SVN 客户端缓存认证克隆并发布")
    func cachedCredentials() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        let tools = ProcessInfo.processInfo.environment["SPOOKY_SVN_BIN"] ?? "/opt/homebrew/bin"
        let git = ProcessInfo.processInfo.environment["SPOOKY_SVN_GIT"] ?? "/opt/homebrew/bin/git"
        let home = fixture.directory.appending(path: "home")
        let config = home.appending(path: ".subversion")
        let server = fixture.directory.appending(path: "auth-server", directoryHint: .notDirectory)
        let target = fixture.directory.appending(path: "auth-clone")
        let executable = fixture.directory.appending(path: "isolated-git")
        try FileManager.default.createDirectory(at: config, withIntermediateDirectories: true)

        // 单独的 svnserve 配置禁匿名访问；用户名和密码只存在于测试目录。
        try run(tools + "/svnadmin", ["create", server.path])
        try run(tools + "/svn", ["--config-dir", config.path, "mkdir", "-qm", "layout", server.absoluteString + "/trunk"])
        try Data("[general]\nanon-access = none\nauth-access = write\npassword-db = passwd\nrealm = Spooky test\n".utf8)
            .write(to: server.appending(path: "conf/svnserve.conf"))
        try Data("[users]\nsvn-user = local-test-only\n".utf8).write(to: server.appending(path: "conf/passwd"))
        try Data("[auth]\npassword-stores =\n".utf8).write(to: config.appending(path: "config"))
        try Data("[global]\nstore-plaintext-passwords = yes\n".utf8)
            .write(to: config.appending(path: "servers"))

        // 与 App 一样，经 GitRunner 启动 git-svn。HOME 指向测试专用的 SVN 客户端配置。
        let wrapper = "#!/bin/sh\nexport HOME=\(GitRunner.shellQuoted(home.path))\nexec \(GitRunner.shellQuoted(git)) \"$@\"\n"
        try Data(wrapper.utf8).write(to: executable)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)

        let (listener, url) = try serve(tools: tools, root: server)
        defer {
            listener.terminate()
            listener.waitUntilExit()
        }

        let clone = RepositoryClone(url: url + "/trunk", destination: .local(path: target.path), svnLayout: .single)
        let operation = { @Sendable in
            clone.start(credentialHandler: nil, onProgress: nil) {
                fixture.runner(at: $0.path, executable: executable.path)
            }
        }
        let error = await #expect(throws: SVNFailure.authentication) { try await operation().value }
        let failure = CoreFailure(error: try #require(error), opening: false, location: clone.destination)
        #expect(failure.standardError == nil && failure.standardOutput == nil)
        #expect(!FileManager.default.fileExists(atPath: target.path))

        // 用原生 SVN 客户端登录，再由 git-svn 读取写入缓存的凭据。
        try run(tools + "/svn", [
            "--config-dir", config.path, "--non-interactive", "--username", "svn-user", "--password", "local-test-only",
            "info", url + "/trunk",
        ])
        // 有些 SVN 发行版只把用户名落盘；夹具在生成的认证记录中补齐测试密码，供 SVN 库实际认证。
        let cache = config.appending(path: "auth/svn.simple")
        let credentials = try FileManager.default.contentsOfDirectory(at: cache, includingPropertiesForKeys: nil)
        let credential = try #require(credentials.first)
        let record = try String(contentsOf: credential, encoding: .utf8)
        if !record.contains("\npassword\n") {
            let entries = "K 8\npasstype\nV 6\nsimple\nK 8\npassword\nV 15\nlocal-test-only\nEND\n"
            try record.replacingOccurrences(of: "END\n", with: entries).write(to: credential, atomically: true, encoding: .utf8)
        }

        _ = try await operation().value
        let runner = fixture.runner(at: target.path, executable: executable.path)
        _ = try await runner.run(["config", "user.name", "SVN Fixture"])
        _ = try await runner.run(["config", "user.email", "svn@example.invalid"])
        try Data("authenticated\n".utf8).write(to: target.appending(path: "tracked.txt"))
        _ = try await runner.run(["add", "tracked.txt"])
        _ = try await runner.run(["commit", "-qm", "authenticated"])

        let service = RepositorySVN(runner: runner)
        let plan = try await service.planPublish(to: "svn")
        try await service.publish(plan) { result in
            #expect(result.revisions == [2] && result.remaining == 0)
        }
        #expect(try await service.pendingRemote() == nil)
    }

    /// 监听系统分配的回环端口，每条连接通过 svnserve 的 inetd 模式处理。
    private func serve(tools: String, root: URL) throws -> (Process, String) {
        let script = """
            require 'socket'
            server = TCPServer.new('127.0.0.1', 0)
            STDOUT.sync = true
            puts server.addr[1]
            loop do
              client = server.accept
              pid = Process.spawn(ARGV[0], '--inetd', '--root', ARGV[1], in: client, out: client)
              client.close
              Process.detach(pid)
            end
            """
        let process = Process()
        let output = Pipe()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/ruby")
        process.arguments = ["-e", script, tools + "/svnserve", root.path]
        process.standardOutput = output
        try process.run()

        let line = String(decoding: output.fileHandleForReading.availableData, as: UTF8.self)
        let port = try #require(Int(line.trimmingCharacters(in: .newlines)))
        return (process, "svn://127.0.0.1:\(port)")
    }

    /// 运行本机 SVN 夹具命令，输出仅来自临时仓库。
    private func run(_ executable: String, _ arguments: [String]) throws {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = arguments
        process.standardOutput = FileHandle.nullDevice
        try process.run()
        process.waitUntilExit()
        try #require(process.terminationStatus == 0)
    }
}
