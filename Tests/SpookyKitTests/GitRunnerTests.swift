import Foundation
import SpookyDomain
import Synchronization
import Testing

@testable import SpookyMacAdapters

// MARK: - GitRunnerTests

/// Git 执行器的 Swift 桥接边界、诊断端口、运行环境与 `immutableRun` 缓存验证。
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
        let transport = TransportRuntime(crypto: RustCryptoAndRandom(), diagnostics: diagnostics)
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
            connection === GitRunner(
                location: .remote(host: "spooky-identity", path: "/srv/caf\u{e9}"),
                transport: transport
            )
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
        first.localSettings = LocalExecutionSettings(
            gitExecutable: program.path,
            customVariables: ["SPOOKY_TEST_MARKER": "one"]
        )
        second.localSettings = LocalExecutionSettings(
            gitExecutable: program.path,
            customVariables: ["SPOOKY_TEST_MARKER": "two"]
        )

        async let firstOutput = firstRunner.run(["status"])
        async let secondOutput = secondRunner.run(["status"])

        let (one, two) = try await (firstOutput, secondOutput)

        #expect(one == Data("one".utf8))
        #expect(two == Data("two".utf8))
    }

    /// 相同的不可变查询只经 Rust 缓存执行一次；参数或输入不同的查询各自执行，失败不缓存。
    @Test("不可变查询经 Rust 缓存复用成功结果")
    func immutableRunCacheBridge() async throws {
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        let log = temporary.directory.appending(path: "invocations")
        let executable = temporary.directory.appending(path: "counting-git")

        let script = """
            #!/bin/sh
            printf 'run\\n' >> \(GitRunner.shellQuoted(log.path))
            for argument in "$@"; do
                if test "$argument" = fail; then printf 'failed\\n' >&2; exit 1; fi
            done
            cat
            printf 'output\\n'
            """

        try Data(script.utf8).write(to: executable)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: executable.path)

        let runner = temporary.runner(at: temporary.directory.path, executable: executable.path)

        let first = try await runner.immutableRun(["log", "abc123"], input: Data("root\n".utf8))
        let second = try await runner.immutableRun(["log", "abc123"], input: Data("root\n".utf8))

        #expect(first == Data("root\noutput\n".utf8))
        #expect(second == first)
        #expect(try invocations(log) == 1)

        _ = try await runner.immutableRun(["log", "abc123"], input: Data("other\n".utf8))
        _ = try await runner.immutableRun(["log", "def456"])

        #expect(try invocations(log) == 3)

        await #expect(throws: GitError.self) { try await runner.immutableRun(["log", "fail"]) }
        await #expect(throws: GitError.self) { try await runner.immutableRun(["log", "fail"]) }

        #expect(try invocations(log) == 5)
    }

    /// 核对 `GitCommand` 薄转发入口保留子命令识别与读写分类。
    @Test("GitCommand 薄转发入口保留读写分类")
    func gitCommandForwarding() {
        let prefix = ["-c", "core.quotepath=false", "--literal-pathspecs", "-C", "directory"]

        #expect(GitCommand.command(in: prefix + ["status", "--porcelain=v2", "-z"]) == "status")
        #expect(GitCommand.isReadOnly(prefix + ["status", "--porcelain=v2", "-z"]))
        #expect(!GitCommand.isReadOnly(prefix + ["apply", "--cached", "-"]))
        #expect(GitCommand.command(in: ["--literal-pathspecs"]) == nil)
    }

    /// 计数文件中每行代表一次进程启动。
    private func invocations(_ log: URL) throws -> Int {
        String(decoding: try Data(contentsOf: log), as: UTF8.self)
            .split(separator: "\n")
            .count
    }
}

// MARK: - Blob Reading & Diff Syntax

extension GitRunnerTests {
    /// 验证 `highlightDiffBlobs` 与 `readBlob` 经 UniFFI 往返、共享不可变缓存并保留 CRLF 字节与边界防御。
    @Test("GitRunner.highlightDiffBlobs 与 readBlob 往返并共享缓存")
    func highlightDiffBlobsAndReadBlobRoundTrip() async throws {
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        try await temporary.initialize()

        let runner = temporary.runner
        let oldSource = "let count = 1\r\n"
        let newSource = "let count = 2\r\nfunc greet() {}\r\n"

        try Data(oldSource.utf8).write(to: temporary.directory.appending(path: "App.swift"))
        _ = try await runner.run(["add", "--", "App.swift"])
        _ = try await runner.run(["commit", "-q", "-m", "v1"])

        try Data(newSource.utf8).write(to: temporary.directory.appending(path: "App.swift"))
        _ = try await runner.run(["add", "--", "App.swift"])
        _ = try await runner.run(["commit", "-q", "-m", "v2"])

        let oldBlob = try await revParse("HEAD~1:App.swift", with: runner)
        let newBlob = try await revParse("HEAD:App.swift", with: runner)
        let commitID = try await revParse("HEAD", with: runner)
        let coordinator = SyntaxHighlightCoordinator()

        let highlighted = try #require(
            try await runner.highlightDiffBlobs(
                oldObjectID: oldBlob,
                oldPath: "App.swift",
                newObjectID: newBlob,
                newPath: "App.swift",
                warningBytes: 1024 * 1024,
                coordinator: coordinator
            )
        )

        #expect(highlighted.old.first?.first?.style == .keyword)
        #expect(highlighted.new.first?.first?.style == .keyword)
        #expect(highlighted.new.dropFirst().first?.first?.style == .keyword)

        // 共享同一运行环境的断路执行器不调用任何子进程，验证 `readBlob` 与二次着色均命中缓存。
        let noGitRunner = temporary.runner(
            at: temporary.directory.path,
            executable: "/nonexistent/spooky-git-must-not-run"
        )

        let rawNewBlob = try await noGitRunner.readBlob(objectID: newBlob)
        #expect(rawNewBlob == Data(newSource.utf8))

        let cachedSame = try #require(
            try await noGitRunner.highlightDiffBlobs(
                oldObjectID: oldBlob,
                oldPath: "App.swift",
                newObjectID: newBlob,
                newPath: "App.swift",
                warningBytes: 1024 * 1024,
                coordinator: coordinator
            )
        )
        #expect(cachedSame.old == highlighted.old && cachedSame.new == highlighted.new)

        let cachedFresh = try #require(
            try await noGitRunner.highlightDiffBlobs(
                oldObjectID: oldBlob,
                oldPath: "App.swift",
                newObjectID: newBlob,
                newPath: "App.swift",
                warningBytes: 1024 * 1024,
                coordinator: SyntaxHighlightCoordinator()
            )
        )
        #expect(cachedFresh.old == highlighted.old && cachedFresh.new == highlighted.new)

        try await verifyBlobGuards(
            runner: runner,
            noGitRunner: noGitRunner,
            oldBlob: oldBlob,
            newBlob: newBlob,
            commitID: commitID,
            coordinator: coordinator
        )
    }

    /// 核对非法/缩写 OID、缺失对象、非 Blob 对象、超阈值与取消任务均按契约返回或抛错。
    private func verifyBlobGuards(
        runner: GitRunner,
        noGitRunner: GitRunner,
        oldBlob: String,
        newBlob: String,
        commitID: String,
        coordinator: SyntaxHighlightCoordinator
    ) async throws {
        await #expect(throws: RepositoryReadError.invalidQuery) {
            try await noGitRunner.readBlob(objectID: "HEAD")
        }

        // 缩写短哈希不具备不可变唯一性，必须被 `readBlob` 与 `highlightDiffBlobs` 拒绝。
        let shortBlob = String(newBlob.prefix(7))

        await #expect(throws: RepositoryReadError.invalidQuery) {
            try await runner.readBlob(objectID: shortBlob)
        }

        await #expect(throws: RepositoryReadError.invalidQuery) {
            try await runner.highlightDiffBlobs(
                oldObjectID: nil,
                oldPath: "App.swift",
                newObjectID: shortBlob,
                newPath: "App.swift",
                warningBytes: 1024 * 1024,
                coordinator: coordinator
            )
        }

        await #expect(throws: GitError.self) {
            try await runner.readBlob(objectID: commitID)
        }

        await #expect(throws: GitError.self) {
            try await runner.highlightDiffBlobs(
                oldObjectID: nil,
                oldPath: "App.swift",
                newObjectID: String(repeating: "f", count: 40),
                newPath: "App.swift",
                warningBytes: 1024 * 1024,
                coordinator: coordinator
            )
        }

        let nonBlob = try await runner.highlightDiffBlobs(
            oldObjectID: nil,
            oldPath: "App.swift",
            newObjectID: commitID,
            newPath: "App.swift",
            warningBytes: 1024 * 1024,
            coordinator: coordinator
        )
        #expect(nonBlob == nil)

        let oversized = try await runner.highlightDiffBlobs(
            oldObjectID: oldBlob,
            oldPath: "App.swift",
            newObjectID: newBlob,
            newPath: "App.swift",
            warningBytes: 4,
            coordinator: coordinator
        )
        #expect(oversized == nil)

        let cancelledTask = Task {
            withUnsafeCurrentTask { $0?.cancel() }

            return try await noGitRunner.highlightDiffBlobs(
                oldObjectID: oldBlob,
                oldPath: "App.swift",
                newObjectID: newBlob,
                newPath: "App.swift",
                warningBytes: 1024 * 1024,
                coordinator: coordinator
            )
        }

        await #expect(throws: CancellationError.self) {
            _ = try await cancelledTask.value
        }
    }

    /// 解析测试仓库中修订表达式对应的完整对象哈希。
    private func revParse(_ revision: String, with runner: GitRunner) async throws -> String {
        let output = try await runner.run(["rev-parse", revision])
        return String(decoding: output, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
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
