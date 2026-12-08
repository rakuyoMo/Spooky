import Foundation
import SpookyDomain
import Synchronization
import Testing

@testable import SpookyMacAdapters

// MARK: - GitRunnerTests

/// git 调用的拼装与执行
struct GitRunnerTests {
    /// 参数作为 shell 数据往返，别名、路径和提交信息都不能执行命令替换。
    @Test("远端参数经过 POSIX shell 后原样保留")
    func remoteShellRoundTrip() async throws {
        let arguments = ["主机'alias", "/path/仓 库'\"\\[*]?", "message ' $HOME `echo injected`\n"]
        let command = ["/usr/bin/printf", "%s\\0"] + arguments

        let result = try await CommandExecutor.execute(
            executable: "/bin/sh",
            processArguments: ["-c", command.map(GitRunner.shellQuoted).joined(separator: " ")]
        )

        let decoded = result.standardOutput.split(separator: 0).map { String(decoding: $0, as: UTF8.self) }

        #expect(decoded == arguments)

        let options = SSHConfiguration().options

        #expect(options.contains("ForwardAgent=no"))
        #expect(options.contains("StrictHostKeyChecking=yes"))
    }

    /// 失败诊断只包含子命令、退出码与类别，凭据不进入消息或字段。
    @Test("Git 失败日志只记子命令名，不记参数")
    func failureLogOmitsArguments() async throws {
        let diagnostics = RecordingGitDiagnostics()
        let transport = TransportRuntime(crypto: AppleCryptoAndRandom(), diagnostics: diagnostics)
        let temporary = try TemporaryRepository(transport: transport)
        defer { temporary.remove() }

        try await temporary.initialize()

        // 使用唯一的假凭据触发真实 Git 失败，诊断端口在命令返回前收到记录。
        let secret = "spooky-secret-" + UUID().uuidString

        await #expect(throws: GitError.self) {
            try await temporary.runner.execute(["show", secret])
        }

        let records = diagnostics.records.withLock { $0 }
        let record = try #require(records.first)

        #expect(records.count == 1)
        #expect(record.category == "GitRunner" && record.level == .error)
        #expect(record.message == "Git 子命令失败")
        #expect(record.fields == [
            DiagnosticEntry("子命令", .public("show")),
            DiagnosticEntry("退出码", .public("128")),
            DiagnosticEntry("类别", .public("commandFailed")),
        ])
        #expect(!String(describing: records).contains(secret))
    }

    /// 服务器上规范等价、字节不同的两个仓库各用各的连接，命令不会送进另一个仓库；本机路径与 macOS 文件系统一样不区分规范化。
    @Test("服务器位置按字节区分仓库与连接")
    func remoteIdentityByBytes() {
        let composed = RepositoryLocation.remote(host: "spooky-identity", path: "/srv/caf\u{e9}")
        let decomposed = RepositoryLocation.remote(host: "spooky-identity", path: "/srv/cafe\u{301}")

        // 仓库身份，以及写队列与连接表的键
        #expect(composed != decomposed)
        #expect(Set([composed, decomposed]).count == 2)

        // 字节不同的各用各的连接，字节相同的共用一条
        let transport = TransportRuntime()
        let connection = GitRunner(location: composed, transport: transport).remote

        #expect(connection !== GitRunner(location: decomposed, transport: transport).remote)
        #expect(
            connection === GitRunner(location: .remote(host: "spooky-identity", path: "/srv/caf\u{e9}"), transport: transport)
                .remote
        )

        // 主机连接的别名同样按字节区分
        #expect(transport.host("spooky-caf\u{e9}") !== transport.host("spooky-cafe\u{301}"))

        // 本机路径按字符串比较
        #expect(RepositoryLocation.local(path: "/srv/caf\u{e9}") == .local(path: "/srv/cafe\u{301}"))
    }

    /// 设置由运行环境提供，已有执行器的下一条命令立即生效，另一实例仍沿用自己的配置。
    @Test("运行环境隔离本机执行设置")
    func isolatedExecutionSettings() async throws {
        let fixture = try TemporaryRepository()
        defer { fixture.remove() }

        let program = fixture.directory.appending(path: "git-settings")
        try Data("#!/bin/sh\nprintf '%s' \"$SPOOKY_TEST_MARKER\"\n".utf8).write(to: program)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: program.path)

        let first = TransportRuntime()
        let second = TransportRuntime()
        let firstRunner = GitRunner(location: fixture.runner.location, transport: first)
        let secondRunner = GitRunner(location: fixture.runner.location, transport: second)

        // 两个执行器都已创建，分别更新其所属运行环境。
        first.localSettings = LocalExecutionSettings(gitExecutable: program.path, customVariables: ["SPOOKY_TEST_MARKER": "one"])
        second.localSettings = LocalExecutionSettings(gitExecutable: program.path, customVariables: ["SPOOKY_TEST_MARKER": "two"])

        async let firstOutput = firstRunner.run(["status"])
        async let secondOutput = secondRunner.run(["status"])

        let (one, two) = try await (firstOutput, secondOutput)
        #expect(one == Data("one".utf8))
        #expect(two == Data("two".utf8))
    }

    /// 地址里的口令不进入错误与流式输出：经凭据中继与不经中继的两条本机路径都替换 Git 原样打出的地址。
    @Test("地址口令不进入错误与输出")
    func urlPasswordStaysOutOfFailures() async throws {
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        try await temporary.initialize()

        // 回环上没有服务的端口立即拒绝连接；子模块克隆失败时 Git 在 stderr 里原样打出带口令的地址
        let secret = "spooky-secret-" + UUID().uuidString
        let address = "https://review:" + secret + "@127.0.0.1:1/repository"
        var relayed = temporary.runner
        relayed.credentialHandler = { _ in nil }

        for runner in [temporary.runner, relayed] {
            let output = Mutex(Data())

            let failure = await #expect(throws: GitError.self) {
                try await runner.execute(["submodule", "add", "--", address, "sub"]) { event in
                    switch event {
                    case .standardOutput(let data), .standardError(let data):
                        output.withLock { $0.append(data) }
                    }
                }
            }

            let error = try #require(failure)
            let streamed = String(decoding: output.withLock { $0 }, as: UTF8.self)

            #expect(error.arguments.contains("https://review:[REDACTED]@127.0.0.1:1/repository"))
            #expect(error.message.contains("https://review:[REDACTED]@127.0.0.1:1/repository"))
            #expect(!error.arguments.joined().contains(secret))
            #expect(!error.message.contains(secret))
            #expect(!streamed.contains(secret))
        }
    }

}

// MARK: - RecordingGitDiagnostics

/// 在调用线程上捕获结构化诊断，核对隐私字段不依赖系统日志入库。
private final class RecordingGitDiagnostics: DiagnosticsPort {
    /// 一条完整诊断，保留消息与字段以检查敏感参数。
    struct Record {
        /// 发出诊断的类型名。
        let category: String

        /// 诊断的严重级别。
        let level: DiagnosticLevel

        /// 不包含用户数据的事件说明。
        let message: String

        /// 已标注隐私级别的字段。
        let fields: [DiagnosticEntry]
    }

    /// 端口收到的全部记录。
    let records = Mutex<[Record]>([])

    /// 原样收下消息与字段，测试可以检查完整输入。
    func log(category: String, level: DiagnosticLevel, message: String, fields: [DiagnosticEntry]) {
        // Git 失败可能并行到达，追加与测试读取使用同一把锁。
        records.withLock {
            $0.append(Record(category: category, level: level, message: message, fields: fields))
        }
    }
}
