import Darwin
import Foundation
import SpookyDomain
import Synchronization
import Testing

@testable import SpookyMacAdapters

// MARK: - LocalProcessExecutorTests

/// 验证 Rust 基础能力替换与本机进程执行器的参数传递、环境隔离、限流和进程树清理。
struct LocalProcessExecutorTests {
    /// 检验 Rust 摘要、安全随机、分片 raw deflate 解压与空设备路径行为。
    @Test("Rust 基础能力替换校验")
    func rustFoundationCapabilities() throws {
        let crypto = RustCryptoAndRandom()

        // 单块与多块 SHA-256 标准向量
        #expect(
            crypto.sha256Hex(Data())
                == "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        )
        #expect(
            crypto.sha256Hex(Data("abc".utf8))
                == "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        )
        #expect(
            crypto.sha256([Data("a".utf8), Data("bc".utf8)])
                == crypto.sha256(Data("abc".utf8))
        )

        // 0 字节与 32 字节安全随机数
        #expect(try crypto.randomBytes(count: 0).isEmpty)

        let firstRandom = try crypto.randomBytes(count: 32)
        let secondRandom = try crypto.randomBytes(count: 32)

        #expect(firstRandom.count == 32)
        #expect(secondRandom.count == 32)
        #expect(firstRandom != secondRandom)

        // 两条同步刷新的 raw deflate 帧按 3 字节分片喂入解压器
        let compressedFrames = Data([
            0xCA, 0x48, 0xCD, 0xC9, 0xC9, 0x57, 0x28, 0x2E, 0xC8, 0xCF, 0xCF, 0xAE, 0x54, 0x00, 0x00,
            0x00, 0x00, 0xFF, 0xFF, 0x2A, 0x4A, 0x2C, 0x57, 0x48, 0x49, 0x4D, 0xCB, 0x49, 0x2C, 0x49,
            0x55, 0x28, 0x2E, 0x29, 0x4A, 0x4D, 0xCC, 0xE5, 0x02, 0x00, 0x00, 0x00, 0xFF, 0xFF,
        ])
        let inflater = crypto.makeRawDeflateInflater()
        var inflated = Data()
        var offset = compressedFrames.startIndex

        while offset < compressedFrames.endIndex {
            let end = min(offset + 3, compressedFrames.endIndex)
            inflated.append(try inflater.inflate(compressedFrames[offset ..< end]))
            offset = end
        }

        #expect(String(decoding: inflated, as: UTF8.self) == "hello spooky raw deflate stream\n")

        let corrupted = Data(repeating: 0xFF, count: 64)

        #expect(throws: CryptoAndRandomError.decompressionFailed) {
            _ = try crypto.makeRawDeflateInflater().inflate(corrupted)
        }

        #expect(GitRunner(location: .local(path: "/")).nullDevicePath == "/dev/null")
    }

    /// 检验原生参数零 shell 展开、自定义与继承环境隔离及 `inputFile` 输入传递。
    @Test("本机进程原生参数、环境隔离与文件输入")
    func argumentsEnvironmentAndInputFile() async throws {
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        let specialArguments = [
            "空 格",
            "'single'",
            "\"double\"",
            "\\backslash\\",
            "line1\nline2",
            "$HOME",
            "$(echo bad)",
            "[*]?",
            "中文参数",
        ]

        let argResult = try await CommandExecutor.execute(
            executable: "/usr/bin/printf",
            processArguments: ["%s\\0"] + specialArguments
        )

        let decodedArgs = argResult.standardOutput
            .split(separator: 0, omittingEmptySubsequences: false)
            .dropLast()
            .map { String(decoding: $0, as: UTF8.self) }

        #expect(decodedArgs == specialArguments)

        // `.custom` 只保留显式传入的变量，不继承宿主环境
        let customEnv = ProcessEnvironment.custom([
            "SPOOKY_ONLY": "custom_value",
        ])
        let customResult = try await CommandExecutor.execute(
            executable: "/bin/sh",
            processArguments: [
                "-c",
                "printf '%s|%s' \"${SPOOKY_ONLY-unset}\" \"${HOME-unset}\"",
            ],
            environment: customEnv
        )

        #expect(String(decoding: customResult.standardOutput, as: UTF8.self) == "custom_value|unset")

        // `.inherit.updating` 支持覆写和 `nil` 移除变量
        let updatedEnv = ProcessEnvironment.inherit
            .updating(["SPOOKY_KEEP": "kept", "SPOOKY_CLEAR": "present"])
            .updating(["SPOOKY_CLEAR": nil, "SPOOKY_ADDED": "added"])

        let inheritResult = try await CommandExecutor.execute(
            executable: "/bin/sh",
            processArguments: [
                "-c",
                "printf '%s|%s|%s' \"${SPOOKY_KEEP-unset}\" \"${SPOOKY_CLEAR-unset}\" \"${SPOOKY_ADDED-unset}\"",
            ],
            environment: updatedEnv
        )

        #expect(String(decoding: inheritResult.standardOutput, as: UTF8.self) == "kept|unset|added")

        // `inputFile` 将大段或含特殊字符的内容直接送达标准输入
        let inputURL = temporary.directory.appending(path: "stdin-payload.bin")
        let payload = Data("来自文件输入\n'\"\\[*]?\0结尾".utf8)
        try payload.write(to: inputURL)

        let fileResult = try await CommandExecutor.execute(
            executable: "/bin/cat",
            processArguments: [],
            inputFile: inputURL
        )

        #expect(fileResult.standardOutput == payload)
    }

    /// 检验缓冲模式输出限流截断并终止子进程，以及流式模式透传 stdout 且保持 stderr 限流。
    @Test("输出限流与流式模式行为")
    func outputLimitsAndStreamedMode() async throws {
        let temporary = try TemporaryRepository()
        defer { temporary.remove() }

        let pidFileURL = temporary.directory.appending(path: "limited-child.pid")

        // 缓冲模式 stdout 超出自定义上限：先将 $$ 写入临时文件，避免 stdout 率先超限中止 stderr 读取导致偶发丢失 PID
        let limitedError = await #expect(throws: GitError.self) {
            try await CommandExecutor.execute(
                executable: "/bin/sh",
                processArguments: [
                    "-c",
                    "printf '%s\\n' \"$$\" > \"$1\"; dd if=/dev/zero bs=1024 count=64 2>/dev/null; exec /bin/sleep 30",
                    "sh",
                    pidFileURL.path,
                ],
                stdoutLimit: 4096
            )
        }

        let failure = try #require(limitedError)
        let pidText = try String(contentsOf: pidFileURL, encoding: .utf8)
            .trimmingCharacters(in: .whitespacesAndNewlines)
        let pid = try #require(Int32(pidText))

        #expect(failure.category == .outputLimitExceeded)
        #expect(!failure.isCancelled)
        #expect(failure.diagnostic == nil)
        #expect(failure.result.standardOutput == Data(repeating: 0, count: 4096))
        #expect(kill(pid, 0) == -1)
        #expect(errno == ESRCH)

        // 流式模式下 stdout 超出 stdoutLimit 仍完整透传至回调，stdout 结果缓冲为空
        let streamedOutput = Mutex(Data())
        let streamedResult = try await CommandExecutor.execute(
            executable: "/bin/sh",
            processArguments: [
                "-c",
                "dd if=/dev/zero bs=1024 count=64 2>/dev/null; printf 'ok' >&2",
            ],
            outputMode: .streamed,
            stdoutLimit: 1024,
            stderrLimit: 64
        ) { event in
            if case .standardOutput(let chunk) = event {
                streamedOutput.withLock { $0.append(chunk) }
            }
        }

        #expect(streamedResult.exitCode == 0)
        #expect(streamedResult.standardOutput.isEmpty)
        #expect(streamedResult.standardError == Data("ok".utf8))
        #expect(streamedOutput.withLock { $0.count } == 65_536)

        // 流式模式下 stderr 仍严格受 stderrLimit 限制
        let stderrLimitError = await #expect(throws: GitError.self) {
            try await CommandExecutor.execute(
                executable: "/bin/sh",
                processArguments: [
                    "-c",
                    "dd if=/dev/zero bs=128 count=1 >&2 2>/dev/null",
                ],
                outputMode: .streamed,
                stdoutLimit: 1024,
                stderrLimit: 64
            )
        }

        #expect(stderrLimitError?.category == .outputLimitExceeded)
        #expect(stderrLimitError?.diagnostic == nil)
        #expect(!(stderrLimitError?.isCancelled ?? true))
        #expect(stderrLimitError?.result.standardError.count == 64)
    }

    /// 检验 Swift Task 取消后 Rust 等待宽限期并强杀包含忽略 `SIGTERM` 后代的完整进程树。
    @Test("Swift Task 取消触发 Rust 进程树彻底清理")
    func taskCancellationKillsTermIgnoringProcessTree() async throws {
        let (stream, continuation) = AsyncStream<Data>.makeStream()

        let task = Task {
            try await CommandExecutor.execute(
                executable: "/bin/sh",
                processArguments: [
                    "-c",
                    """
                    trap '' TERM
                    /bin/sleep 30 &
                    grandchild=$!
                    printf '%s\\n%s\\n' "$$" "$grandchild"
                    wait "$grandchild"
                    """,
                ],
                cancellationGrace: .milliseconds(150)
            ) { event in
                if case .standardOutput(let chunk) = event {
                    continuation.yield(chunk)
                }
            }
        }

        let (parentPid, grandchildPid, collectedOutput) = try await collectTwoPids(from: stream)

        task.cancel()
        continuation.finish()

        let error = await #expect(throws: GitError.self) {
            try await task.value
        }

        let cancelledError = try #require(error)

        #expect(cancelledError.category == .cancelled)
        #expect(cancelledError.isCancelled)
        #expect(cancelledError.diagnostic == nil)
        #expect(cancelledError.result.standardOutput.starts(with: collectedOutput))
        #expect(kill(parentPid, 0) == -1)
        #expect(errno == ESRCH)
        #expect(kill(grandchildPid, 0) == -1)
        #expect(errno == ESRCH)
    }
}

// MARK: - Private

extension LocalProcessExecutorTests {
    /// 从流式标准输出中收集前两行，解析父进程与孙进程的 PID。
    private func collectTwoPids(
        from stream: AsyncStream<Data>
    ) async throws -> (parentPid: Int32, grandchildPid: Int32, collectedOutput: Data) {
        var collected = Data()

        for await chunk in stream {
            collected.append(chunk)

            let lines = String(decoding: collected, as: UTF8.self)
                .split(separator: "\n", omittingEmptySubsequences: false)

            if lines.count >= 3 {
                let parentPid = try #require(Int32(lines[0]))
                let grandchildPid = try #require(Int32(lines[1]))
                return (parentPid, grandchildPid, collected)
            }
        }

        Issue.record("未能在进程退出前收到父进程与孙进程的 PID")
        throw CancellationError()
    }
}
