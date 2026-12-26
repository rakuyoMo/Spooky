import Darwin
import Foundation
import Testing
import TestSupport

@testable import SpookyMacAdapters

// MARK: - ResourceReleaseTests

/// 子进程、文件描述符与临时文件在成功、失败、取消三条路径上都必须释放。
struct ResourceReleaseTests {
    /// 取消先发送 TERM：Git 这类程序可以在退出前移除自己的锁文件；忽略 TERM 的进程在宽限期后由 KILL 结束，不会遗留在后台。
    @Test("取消先发 TERM 让进程清理锁文件，忽略 TERM 的进程在宽限期后被强制结束")
    func cancellation() async throws {
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        let lock = temporary.directory.appending(path: "index.lock")

        // 与 Git 一样在信号处理里直接删除锁文件：处理中再启动 rm 这类进程，负载高时可能赶不上宽限期后的 KILL
        let locking = try script(in: temporary, name: "locking-git", interpreter: "/usr/bin/perl", body: """
            use File::Basename;

            my $lock = dirname($0) . '/index.lock';
            $SIG{TERM} = sub { unlink $lock; exit 143 };

            open(my $file, '>', $lock) or die;
            close($file);

            $| = 1;
            print "$$\\n";
            sleep 1 while 1;
            """)

        let graceful = try await cancelAfterStart(temporary.runner(at: "/", executable: locking.path))

        #expect(!FileManager.default.fileExists(atPath: lock.path))
        #expect(kill(graceful, 0) == -1 && errno == ESRCH)

        // 忽略 TERM 的进程：取消要等满宽限期才以 KILL 结束它
        let stubborn = try script(in: temporary, name: "stubborn-git", body: """
            trap '' TERM
            printf '%s\\n' "$$"
            exec /bin/sleep 30
            """)

        let forced = try await cancelAfterStart(temporary.runner(at: "/", executable: stubborn.path))

        #expect(kill(forced, 0) == -1 && errno == ESRCH)
    }

    /// 反复执行命令与常驻通道各条结束路径后，进程打开的描述符数量不随次数增长。
    ///
    /// 在只运行这一项的子进程里依次检查 `GitRunner` 与 ``RemoteConnection``：数的是整个进程打开的描述符，
    /// 与其它测试同在一个进程时，它们的连接与管道也会算进来。
    @Test("成功、失败、取消与常驻通道各结束路径都释放文件描述符")
    func descriptors() async {
        await #expect(processExitsWith: .success) {
            try await runGitRunnerDescriptorLeakCheck()
            try await runChannelDescriptorLeakCheck()
        }
    }

    /// 本机凭据回调的私有会话目录在成功、失败和取消后都被删除。
    @Test("本机凭据会话目录在三条路径上删除")
    func credentialSessions() async throws {
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        let executable = try script(in: temporary, name: "session-git", body: """
            printf '%s\\n' "$SPOOKY_SESSION"
            for argument in "$@"; do
                case "$argument" in
                    failing) exit 1 ;;
                    waiting) exec /bin/sleep 30 ;;
                esac
            done
            """)

        var runner = temporary.runner(at: temporary.directory.path, executable: executable.path)

        runner.credentialHandler = { _ in nil }

        let succeeded = try await runner.execute(["fetch", "succeeding"])
        let failure = await #expect(throws: GitError.self) { try await runner.execute(["fetch", "failing"]) }

        // 等脚本输出会话目录后取消
        let (stream, continuation) = AsyncStream<Data>.makeStream()

        let waiting = Task {
            try await runner.execute(["fetch", "waiting"]) {
                if case .standardOutput(let data) = $0 {
                    continuation.yield(data)
                }
            }
        }

        var cancelled = Data()

        for await data in stream {
            cancelled.append(data)

            if cancelled.contains(10) {
                break
            }
        }

        waiting.cancel()
        continuation.finish()
        _ = await waiting.result

        for output in [succeeded.standardOutput, failure?.result.standardOutput ?? Data(), cancelled] {
            let session = String(decoding: output, as: UTF8.self).trimmingCharacters(in: .newlines)

            #expect(session.hasPrefix("/tmp/spooky-local-"), "\(session)")
            #expect(!FileManager.default.fileExists(atPath: session), "\(session)")
        }
    }
}

// MARK: - Helpers

/// 写入可执行的测试脚本，只放在本测试的临时目录中；默认由 `/bin/sh` 解释。
private func script(
    in temporary: TemporaryRepository,
    name: String,
    interpreter: String = "/bin/sh",
    body: String
) throws -> URL {
    let url = temporary.directory.appending(path: name)

    try Data(("#!" + interpreter + "\n" + body + "\n").utf8).write(to: url)
    try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: url.path)

    return url
}

/// 等到脚本输出自己的 PID 后取消，返回该 PID 供检查进程是否已经结束。
private func cancelAfterStart(_ runner: GitRunner) async throws -> Int32 {
    let (stream, continuation) = AsyncStream<Data>.makeStream()

    let task = Task {
        // 进程意外提前退出时结束输出流，测试不会一直等待 PID
        defer { continuation.finish() }

        return try await runner.execute(["status"]) {
            if case .standardOutput(let data) = $0 {
                continuation.yield(data)
            }
        }
    }

    var output = Data()

    for await data in stream {
        output.append(data)

        if output.contains(10) {
            break
        }
    }

    task.cancel()
    continuation.finish()

    let error = await #expect(throws: GitError.self) { try await task.value }

    #expect(error?.isCancelled ?? false)

    return try #require(Int32(String(decoding: output, as: UTF8.self).trimmingCharacters(in: .newlines)))
}

/// 在隔离的子进程内执行 6 轮成功、失败与取消路径，并核对文件描述符增量没有随次数增长。
private func runGitRunnerDescriptorLeakCheck() async throws {
    let temporary = try TemporaryRepository()
    defer { temporary.remove() }

    try await temporary.initialize()

    let waiting = try script(in: temporary, name: "waiting-git", body: """
        printf '%s\\n' "$$"
        exec /bin/sleep 30
        """)

    let cancelling = temporary.runner(at: "/", executable: waiting.path)

    // 先预热一轮成功、失败与取消路径，避免首次懒加载运行时句柄混入基线计数。
    _ = try await temporary.runner.execute(["status", "--porcelain=v2", "-z"])
    _ = try? await temporary.runner.execute(["rev-parse", "--verify", "missing-revision"])
    _ = try? await cancelAfterStart(cancelling)

    let before = try openDescriptors()

    for _ in 0 ..< 6 {
        _ = try await temporary.runner.execute(["status", "--porcelain=v2", "-z"])

        await #expect(throws: GitError.self) {
            try await temporary.runner.execute(
                ["rev-parse", "--verify", "missing-revision"],
                input: Data("unused input".utf8)
            )
        }

        _ = try await cancelAfterStart(cancelling)
    }

    let after = try openDescriptors()

    // 任一条路径每次泄漏一个，6 次即多出 6 个。
    #expect(after - before < 6)
}

/// 在隔离的子进程内执行 6 轮常驻通道四条结束路径，并核对文件描述符增量没有随次数增长。
private func runChannelDescriptorLeakCheck() async throws {
    let temporary = try TemporaryRepository()
    defer { temporary.remove() }
    try await temporary.initialize()

    let home = temporary.directory.appending(path: "home")
    try FileManager.default.createDirectory(at: home, withIntermediateDirectories: false)

    let fakeSSH = try script(in: temporary, name: "fake-ssh", body: """
        last=""
        for arg in "$@"; do
            last="$arg"
        done
        exec /bin/sh -c "$last"
        """)
    let exitingSSH = try script(in: temporary, name: "exiting-ssh", body: "exit 3")
    let gate = try ProcessGate(in: temporary.directory, name: "channel-open-gate")
    let blockingSSH = try script(in: temporary, name: "blocking-ssh", body: """
        if \(gate.claim); then
            exec /bin/sleep 60
        fi
        exec /bin/sleep 60
        """)

    let before = try openDescriptors()

    for _ in 0 ..< 6 {
        try await runChannelReleaseRound(
            repositoryPath: temporary.directory.path,
            homePath: home.path,
            fakeSSHPath: fakeSSH.path,
            exitingSSHPath: exitingSSH.path,
            blockingSSHPath: blockingSSH.path,
            gate: gate
        )
    }

    let after = try openDescriptors()

    // 任一条路径每次泄漏一个，6 次即多出 6 个。
    #expect(after - before < 6)
}

/// 运行一轮四条常驻通道结束路径：正常关闭、强杀中断、启动失败与打开期间取消。
private func runChannelReleaseRound(
    repositoryPath: String,
    homePath: String,
    fakeSSHPath: String,
    exitingSSHPath: String,
    blockingSSHPath: String,
    gate: ProcessGate
) async throws {
    let environment = [
        "HOME": homePath,
        "GIT_CONFIG_GLOBAL": "/dev/null",
        "GIT_CONFIG_SYSTEM": "/dev/null",
        "GIT_CONFIG_NOSYSTEM": "1",
    ]

    // 1. 正常打开、执行一条只读命令并关闭
    let normal = RemoteConnection(
        host: "release-ok",
        path: repositoryPath,
        configuration: SSHConfiguration(executable: fakeSSHPath, remoteEnvironment: environment)
    )
    _ = try await normal.open()
    _ = try await normal.execute(["status", "--porcelain=v2", "-z"])
    await normal.close()

    // 2. 正常打开后强杀通道进程，等待状态转为不可用后关闭
    let interrupted = RemoteConnection(
        host: "release-kill",
        path: repositoryPath,
        configuration: SSHConfiguration(executable: fakeSSHPath, remoteEnvironment: environment)
    )
    _ = try await interrupted.open()
    let states = await interrupted.states()
    try await interrupted.interruptMaster()

    for await state in states where state == .unavailable {
        break
    }

    await interrupted.close()

    // 3. 通道进程启动即异常退出（exit 3）导致 open 失败
    let failed = RemoteConnection(
        host: "release-exit",
        path: repositoryPath,
        configuration: SSHConfiguration(executable: exitingSSHPath, remoteEnvironment: environment)
    )

    await #expect(throws: RemoteConnectionError.self) {
        try await failed.open()
    }

    await failed.close()

    // 4. 通道进程阻塞在 open 期间被取消并抛出 CancellationError
    try gate.arm()
    let blocked = RemoteConnection(
        host: "release-cancel",
        path: repositoryPath,
        configuration: SSHConfiguration(executable: blockingSSHPath, remoteEnvironment: environment)
    )
    let opening = Task { try await blocked.open() }
    await gate.arrival()
    opening.cancel()

    await #expect(throws: CancellationError.self) {
        try await opening.value
    }

    await blocked.close()
}

/// 当前进程打开的文件描述符数量。
private func openDescriptors() throws -> Int {
    try FileManager.default.contentsOfDirectory(atPath: "/dev/fd").count
}
