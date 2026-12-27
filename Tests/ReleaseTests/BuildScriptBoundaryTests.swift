import Darwin
import Foundation
import Synchronization
import Testing

// MARK: - BuildScriptBoundaryTests

/// 构建与测量脚本边界测试：验证 Python 经 `mise exec -- python3` 调用以及 `measure-build.sh` 收到 `SIGTERM` 时的清理与采样输出。
@Suite("CI 构建脚本边界测试")
struct BuildScriptBoundaryTests {
    /// 在 `PATH` 最前放置记录参数的假 `mise` 脚本，验证 `local-cache.sh` 与 `prune-rust-target.sh`
    /// 在 `mise` 可用时统一通过 `mise exec -- python3` 执行 Python 并正常退出 0。
    @Test("local-cache 与 prune-rust-target 在 mise 可用时通过 mise exec -- python3 执行")
    func cacheAndPruneScriptsInvokePythonViaMise() async throws {
        let root = FileManager.default.temporaryDirectory
            .appending(path: "spooky-script-python-\(UUID().uuidString)", directoryHint: .isDirectory)
        defer { try? FileManager.default.removeItem(at: root) }

        let stubBin = root.appending(path: "stub-bin", directoryHint: .isDirectory)
        let cacheRoot = root.appending(path: "cache-root", directoryHint: .isDirectory)
        let workBase = root.appending(path: "work-base", directoryHint: .isDirectory)
        let targetDir = root.appending(path: "target", directoryHint: .isDirectory)
        let outputFile = root.appending(path: "github-output.txt")
        let invocationLog = root.appending(path: "mise-invocations.log")

        try FileManager.default.createDirectory(at: stubBin, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: cacheRoot, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: workBase, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: targetDir, withIntermediateDirectories: true)
        try Data("hello".utf8).write(to: workBase.appending(path: "sample.txt"))
        try Data().write(to: outputFile)

        // 安装透传假 `mise`：记录传入前缀并把 `exec --` 之后的命令转交给真实可执行文件。
        let fakeMise = stubBin.appending(path: "mise")
        let fakeMiseScript = """
            #!/bin/sh
            printf '%s %s %s\\n' "$1" "$2" "$3" >> "\(invocationLog.path)"
            if [ "$1" = "exec" ] && [ "$2" = "--" ]; then
                shift 2
                exec "$@"
            fi
            exit 99
            """
        try Data(fakeMiseScript.utf8).write(to: fakeMise)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: fakeMise.path)

        let basePath = ProcessInfo.processInfo.environment["PATH"] ?? "/usr/bin:/bin"
        let wrappedEnv: [String: String] = [
            "PATH": "\(stubBin.path):\(basePath)",
            "SPOOKY_LOCAL_CACHE_DIR": cacheRoot.path,
            "GITHUB_OUTPUT": outputFile.path,
        ]

        // 验证 `local-cache.sh` 经 `mise exec -- python3` 执行。
        let localCacheScript = ReleaseFixture.package.appending(path: "scripts/ci/local-cache.sh").path
        let cacheResult = try await ReleaseFixture.run(
            "/bin/bash",
            [
                localCacheScript,
                "save",
                "--bucket", "cache-test",
                "--key", "k1",
                "--base", workBase.path,
                "sample.txt",
            ],
            in: root,
            environment: wrappedEnv
        )
        #expect(
            cacheResult.status == 0,
            "local-cache.sh must succeed when invoking python3 via mise (status=\(cacheResult.status))"
        )

        // 核验 `local-cache.sh` 确已写入隔离的 `SPOOKY_LOCAL_CACHE_DIR/cache-test` 桶产物。
        let savedBucketDir = cacheRoot.appending(path: "cache-test", directoryHint: .isDirectory)
        let savedEntries = try FileManager.default.contentsOfDirectory(atPath: savedBucketDir.path)
        #expect(
            savedEntries.contains { $0.hasSuffix(".key") },
            "local-cache.sh must write a .key metadata file under isolated cacheRoot/cache-test"
        )
        #expect(
            savedEntries.contains { $0.hasSuffix(".tar.zst") || $0.hasSuffix(".tar") },
            "local-cache.sh must write a cache archive under isolated cacheRoot/cache-test"
        )

        // 验证 `prune-rust-target.sh` 经 `mise exec -- python3` 执行。
        let pruneScript = ReleaseFixture.package.appending(path: "scripts/ci/prune-rust-target.sh").path
        let pruneResult = try await ReleaseFixture.run(
            "/bin/bash",
            [pruneScript, targetDir.path],
            in: root,
            environment: wrappedEnv
        )
        #expect(
            pruneResult.status == 0,
            "prune-rust-target.sh must succeed when invoking python3 via mise (status=\(pruneResult.status))"
        )

        let invocations = try String(contentsOf: invocationLog, encoding: .utf8)
            .split(whereSeparator: \.isNewline)
            .map(String.init)
        #expect(invocations.count >= 2)
        #expect(invocations.allSatisfy { $0 == "exec -- python3" })
    }

    /// 验证 `measure-build.sh` 收到 `SIGTERM` 时仍输出采样统计头并回收后台 `top` 与被包裹子进程。
    @Test("measure-build.sh 收到 SIGTERM 时仍输出采样统计头并回收全部子进程")
    func measureBuildOnSigtermReportsSamplesAndReapsChildren() async throws {
        let root = FileManager.default.temporaryDirectory
            .appending(path: "spooky-measure-sigterm-\(UUID().uuidString)", directoryHint: .isDirectory)
        defer { try? FileManager.default.removeItem(at: root) }

        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)

        let readyFifo = root.appending(path: "ready.fifo")
        let holdFifo = root.appending(path: "hold.fifo")
        let childPIDFile = root.appending(path: "child.pid")
        #expect(mkfifo(readyFifo.path, 0o600) == 0)
        #expect(mkfifo(holdFifo.path, 0o600) == 0)

        let measureScript = ReleaseFixture.package.appending(path: "scripts/ci/measure-build.sh").path
        let childCmd =
            "echo $$ > '\(childPIDFile.path)'; printf 'ready\\n' > '\(readyFifo.path)'; read _ < '\(holdFifo.path)'"

        let outcome = try await Task.detached {
            try Self.runMeasureBuildAndSendSigterm(
                measureScript: measureScript,
                childCmd: childCmd,
                readyFifo: readyFifo,
                holdFifo: holdFifo,
                childPIDFile: childPIDFile,
                workingDirectory: root
            )
        }.value

        #expect(
            outcome.stdout.contains("::group::runner 资源采样"),
            "measure-build.sh must still print sample group header when terminated by SIGTERM"
        )
        #expect(
            !outcome.samplerStillAlive,
            "measure-build.sh must reap its background top sampler process on SIGTERM"
        )
        #expect(
            !outcome.childStillAlive,
            "measure-build.sh must terminate and reap the wrapped build child process on SIGTERM"
        )
    }
}

// MARK: - Helpers

extension BuildScriptBoundaryTests {
    /// `measure-build.sh` 收到 `SIGTERM` 后的观测结果。
    private struct MeasureSigtermOutcome: Sendable {
        /// 捕获的标准输出文本。
        let stdout: String

        /// 后台 `top` 采样进程是否残留存活。
        let samplerStillAlive: Bool

        /// 被包裹子命令进程是否残留存活。
        let childStillAlive: Bool
    }

    /// 启动 `measure-build.sh`、确定性等待子命令就绪并观测 `top` 与子进程 PID，随后发送 `SIGTERM` 并回收任何残留子进程。
    private static func runMeasureBuildAndSendSigterm(
        measureScript: String,
        childCmd: String,
        readyFifo: URL,
        holdFifo: URL,
        childPIDFile: URL,
        workingDirectory: URL
    ) throws -> MeasureSigtermOutcome {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/bash")
        process.arguments = [measureScript, "/bin/sh", "-c", childCmd]
        process.currentDirectoryURL = workingDirectory
        process.standardInput = FileHandle.nullDevice

        let outPipe = Pipe()
        let errPipe = Pipe()
        process.standardOutput = outPipe
        process.standardError = errPipe

        let stdoutBox = Mutex(Data())
        let drainGroup = DispatchGroup()

        drainGroup.enter()
        DispatchQueue.global().async {
            let data = outPipe.fileHandleForReading.readDataToEndOfFile()
            stdoutBox.withLock { $0 = data }
            drainGroup.leave()
        }

        drainGroup.enter()
        DispatchQueue.global().async {
            _ = errPipe.fileHandleForReading.readDataToEndOfFile()
            drainGroup.leave()
        }

        let exited = DispatchSemaphore(value: 0)
        process.terminationHandler = { _ in exited.signal() }

        try process.run()

        // 确定性读取就绪 FIFO，确保 `measure-build.sh` 已拉起后台 `top` 与被测子命令。
        let fd = open(readyFifo.path, O_RDONLY)
        if fd >= 0 {
            var buf = [UInt8](repeating: 0, count: 16)
            _ = read(fd, &buf, buf.count)
            close(fd)
        }

        let samplerPID = findChildTopPID(parentPID: process.processIdentifier)
        let childPID = (try? String(contentsOf: childPIDFile, encoding: .utf8))
            .flatMap { Int32($0.trimmingCharacters(in: .whitespacesAndNewlines)) }

        kill(process.processIdentifier, SIGTERM)
        exited.wait()

        // 检查后台 `top` 与被包裹子命令是否残留；若残留则立即回收，防止孤儿进程或管道悬挂。
        let samplerStillAlive = checkAliveAndReap(samplerPID)
        let childStillAlive = checkAliveAndReap(childPID)

        let releaseFD = open(holdFifo.path, O_WRONLY | O_NONBLOCK)
        if releaseFD >= 0 {
            let byte: [UInt8] = [0x0A]
            _ = write(releaseFD, byte, 1)
            close(releaseFD)
        }

        drainGroup.wait()

        let stdout = stdoutBox.withLock { String(decoding: $0, as: UTF8.self) }
        return MeasureSigtermOutcome(
            stdout: stdout,
            samplerStillAlive: samplerStillAlive,
            childStillAlive: childStillAlive
        )
    }

    /// 检查给定 PID 是否仍存活，若仍存活则发送 `SIGKILL` 回收。
    private static func checkAliveAndReap(_ pid: Int32?) -> Bool {
        guard let pid else {
            return false
        }

        let alive = kill(pid, 0) == 0

        if alive {
            kill(pid, SIGKILL)
        }

        return alive
    }

    /// 通过 `pgrep -P <parentPID> top` 查找 `measure-build.sh` 拉起的后台采样器 PID。
    private static func findChildTopPID(parentPID: Int32) -> Int32? {
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/usr/bin/pgrep")
        proc.arguments = ["-P", "\(parentPID)", "top"]
        let pipe = Pipe()
        proc.standardOutput = pipe
        proc.standardError = FileHandle.nullDevice

        let done = DispatchSemaphore(value: 0)
        proc.terminationHandler = { _ in done.signal() }

        do {
            try proc.run()
            let data = pipe.fileHandleForReading.readDataToEndOfFile()
            done.wait()

            return String(decoding: data, as: UTF8.self)
                .split(whereSeparator: \.isNewline)
                .first
                .flatMap { Int32($0.trimmingCharacters(in: .whitespaces)) }
        } catch {
            return nil
        }
    }
}
