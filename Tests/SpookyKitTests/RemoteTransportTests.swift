import Foundation
import Synchronization
import Testing

@testable import SpookyMacAdapters

/// 不访问网络的传输协议回归测试。
struct RemoteTransportTests {
    /// 仓库里的远端包装器，包装器的模式直接在本机运行。
    static let wrapper = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()
        .deletingLastPathComponent()
        .deletingLastPathComponent()
        .appending(path: "Sources/SpookyMacAdapters/Resources/spooky-remote.pl")

    /// 系统 SSH 参数禁止交互提示、代理转发、端口转发与连接复用控制套接字。
    @Test("SSH 选项禁止 ControlMaster 与反向隧道")
    func sshOptionsForbidControlMasterAndReverseTunnel() {
        let options = SSHConfiguration().options

        #expect(options.contains("BatchMode=yes"))
        #expect(options.contains("ForwardAgent=no"))
        #expect(options.contains("StrictHostKeyChecking=yes"))
        #expect(options.contains("ClearAllForwardings=yes"))

        #expect(!options.contains("-R"))
        #expect(!options.contains { option in
            option.contains("ControlMaster")
                || option.contains("ControlPath")
                || option.contains("ControlPersist")
        })
    }

    /// 包装器的单文件流式读取模式按原字节输出文件，区分缺失与目录或权限错误。
    @Test("包装器 read-file 模式输出原始字节并区分错误退出码")
    func wrapperReadFileMode() async throws {
        let directory = FileManager.default.temporaryDirectory.appending(path: "spooky-read-file-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: directory) }

        let regular = directory.appending(path: "文件 ' [*].bin")
        let content = Data([0, 1, 2, 255]) + Data("内容\n".utf8)
        try content.write(to: regular)

        let normal = try await standaloneWrapper(["read-file", regular.path])

        #expect(normal.exitCode == 0)
        #expect(normal.standardOutput == content)
        #expect(normal.standardError.isEmpty)

        let missing = try await standaloneWrapper(["read-file", directory.appending(path: "missing").path])

        #expect(missing.exitCode == 2)

        let locked = directory.appending(path: "locked")
        try Data("x".utf8).write(to: locked)
        try FileManager.default.setAttributes([.posixPermissions: 0], ofItemAtPath: locked.path)

        let folder = try await standaloneWrapper(["read-file", directory.path])
        let denied = try await standaloneWrapper(["read-file", locked.path])

        #expect(folder.exitCode == 1)
        #expect(String(decoding: folder.standardError, as: UTF8.self) == directory.path + ": Is a directory\n")
        #expect(denied.exitCode == 1)
        #expect(String(decoding: denied.standardError, as: UTF8.self) == locked.path + ": Permission denied\n")
    }

    /// 口令的不同字节分别到达时，日志和失败结果都不能泄露原文。
    @Test("跨块口令脱敏与原始诊断保留")
    func secretRedaction() {
        let secret = Data("secret-'中文-$".utf8)
        let captured = Mutex(Data())
        let redactor = RemoteOutputRedactor(arguments: [], values: { [secret] }) {
            if case .standardError(let data) = $0 { captured.withLock { $0.append(data) } }
        }
        let message = Data("before ".utf8) + secret + Data(" after\n".utf8)
        for byte in message { redactor.receive(.standardError(Data([byte]))) }
        redactor.finish()
        let expected = Data("before [REDACTED] after\n".utf8)
        #expect(captured.withLock { $0 } == expected)
        #expect(redactor.result(result(stderr: message, exit: 1)).standardError == expected)
    }

    /// 参数里地址带的口令换成占位文字：结果的参数、逐字节到达的输出与结果里的输出都不留原文，解码后的写法同样替换；
    /// 只有账号的地址与其它参数原样保留。
    @Test("地址口令的参数与输出脱敏")
    func urlPasswordRedaction() {
        let arguments = [
            "-c", "remote.origin.url=https://review:p%40ss@example.invalid/a.git",
            "ls-remote", "--", "ssh://git:secret@[::1]:22/b", "https://user@example.invalid:8443/c",
        ]
        let captured = Mutex(Data())

        let redactor = RemoteOutputRedactor(arguments: arguments, values: { [] }) {
            if case .standardError(let data) = $0 { captured.withLock { $0.append(data) } }
        }

        // Git 原样打出地址，口令可能被拆在任意两个输出块之间
        let message = Data("clone of 'https://review:p%40ss@example.invalid/a.git' failed: p@ss secret\n".utf8)

        for byte in message { redactor.receive(.standardError(Data([byte]))) }
        redactor.finish()

        let failed = GitCommandResult(
            arguments: arguments,
            standardOutput: Data(),
            standardError: message,
            terminationStatus: .exited(128),
            isCancelled: false
        )
        let expected = Data(
            "clone of 'https://review:[REDACTED]@example.invalid/a.git' failed: [REDACTED] [REDACTED]\n".utf8
        )

        #expect(captured.withLock { $0 } == expected)
        #expect(redactor.result(failed).standardError == expected)

        #expect(failed.arguments == [
            "-c", "remote.origin.url=https://review:[REDACTED]@example.invalid/a.git",
            "ls-remote", "--", "ssh://git:[REDACTED]@[::1]:22/b", "https://user@example.invalid:8443/c",
        ])
    }

    /// 包装器替换写入：经符号链接写到它指向的文件并沿用权限位；输入提前结束或读到一半被 TERM 结束时原文件不变，不留临时文件。
    @Test("包装器替换写入的权限、符号链接与中途结束")
    func wrapperReplacement() async throws {
        let directory = FileManager.default.temporaryDirectory.appending(path: "spooky-replace-" + UUID().uuidString)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: directory) }

        let target = directory.appending(path: "run.sh")
        let link = directory.appending(path: "link")
        try Data("old\n".utf8).write(to: target)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: target.path)
        try FileManager.default.createSymbolicLink(atPath: link.path, withDestinationPath: "run.sh")

        // 经符号链接写入：链接保留，指向的文件换成新内容，可执行权限照旧
        _ = try await CommandExecutor.execute(
            executable: "/usr/bin/perl",
            processArguments: [Self.wrapper.path, "replace", link.path, "4"],
            input: Data("new\n".utf8)
        )

        #expect(try FileManager.default.destinationOfSymbolicLink(atPath: link.path) == "run.sh")
        #expect(try Data(contentsOf: target) == Data("new\n".utf8))
        #expect(try FileManager.default.attributesOfItem(atPath: target.path)[.posixPermissions] as? Int == 0o755)

        // 输入不到声明的字节数就结束，如连接中途断开：失败退出，原文件不变
        let incomplete = await #expect(throws: GitError.self) {
            try await CommandExecutor.execute(
                executable: "/usr/bin/perl",
                processArguments: [Self.wrapper.path, "replace", target.path, "100"],
                input: Data("partial".utf8)
            )
        }

        #expect(incomplete?.message == "incomplete content\n")
        #expect(try Data(contentsOf: target) == Data("new\n".utf8))

        // 读到一半被 TERM 结束，如取消写入：原文件不变
        try await terminateReplacement(of: target, in: directory)

        #expect(try Data(contentsOf: target) == Data("new\n".utf8))
        #expect(try FileManager.default.contentsOfDirectory(atPath: directory.path).sorted() == ["link", "run.sh"])
    }

    /// 单独启动包装器执行一个模式，接受任何退出码。
    ///
    /// - Parameter arguments: 模式与它的参数。
    func standaloneWrapper(_ arguments: [String]) async throws -> GitCommandResult {
        try await CommandExecutor.execute(
            executable: "/usr/bin/perl",
            processArguments: [Self.wrapper.path] + arguments,
            acceptedExitCodes: Set(0 ... 255)
        )
    }

    /// 启动替换写入并让输入一直打开，等目录里出现临时文件、包装器停在读取上时发 TERM，再等它退出。
    ///
    /// - Parameters:
    ///   - target: 要替换的文件。
    ///   - directory: 目标所在的目录，临时文件建在这里。
    private func terminateReplacement(of target: URL, in directory: URL) async throws {
        let descriptor = Darwin.open(directory.path, O_EVTONLY | O_CLOEXEC)
        try #require(descriptor >= 0)

        // 目录里新建条目时收到写事件，事件来得比等待早时留着最近的一次
        let watcher = DispatchSource.makeFileSystemObjectSource(
            fileDescriptor: descriptor,
            eventMask: .write,
            queue: .global()
        )
        let (changes, changed) = AsyncStream<Void>.makeStream(bufferingPolicy: .bufferingNewest(1))
        watcher.setEventHandler { changed.yield() }
        watcher.setCancelHandler { Darwin.close(descriptor) }
        defer { watcher.cancel() }

        // 先等目录监听挂好再启动写入，短命的子进程也不会在监听之前改动目录。
        await withCheckedContinuation { (registered: CheckedContinuation<Void, Never>) in
            watcher.setRegistrationHandler { registered.resume() }
            watcher.resume()
        }

        let process = Process()
        let input = Pipe()
        let (exits, exited) = AsyncStream<Void>.makeStream()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/perl")
        process.arguments = [Self.wrapper.path, "replace", target.path, "100"]
        process.standardInput = input
        process.terminationHandler = { _ in
            changed.finish()
            exited.finish()
        }
        try process.run()

        defer {
            if process.isRunning { process.terminate() }

            try? input.fileHandleForWriting.close()
        }

        var started = false

        for await _ in changes {
            let names = try FileManager.default.contentsOfDirectory(atPath: directory.path)

            if names.contains(where: { $0.hasPrefix(".spooky-") }) {
                started = true
                break
            }
        }

        // 提前退出的包装器不能证明中途取消会清掉临时文件。
        try #require(started)
        process.terminate()

        for await _ in exits { }
    }

    /// 协议测试的输入只包含输出字节与退出码。
    private func result(stderr: Data, exit: Int32) -> GitCommandResult {
        GitCommandResult(
            arguments: ["test"],
            standardOutput: Data(),
            standardError: stderr,
            terminationStatus: .exited(exit),
            isCancelled: false
        )
    }
}
