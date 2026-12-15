import Darwin
import Foundation
import SpookyDomain
import Synchronization
import Testing

@testable import SpookyMacAdapters

// MARK: - LocalCallbackRelayTests

/// 基于真实 `LocalCallbackSession`、`spooky-callback` 二进制与本地回环 TCP 中继的端到端集成测试。
struct LocalCallbackRelayTests {
    /// 覆盖全部五类回调模式、GPG loopback 签名通道以及非交互请求标记。
    @Test("覆盖全部五类回调模式与非交互标记")
    func allFiveCallbackKinds() async throws {
        let recorded = Mutex<[RemoteCallbackRequest]>([])
        let editorDirectory = try makeTemporaryDirectory(prefix: "spooky-cb-editor-")
        defer { try? FileManager.default.removeItem(at: editorDirectory) }

        let session = try LocalCallbackSession(host: "relay-all-kinds") { request in
            recorded.withLock { $0.append(request) }

            return Self.handleAllKindsRequest(request)
        }
        defer { session.close() }

        try await verifyCredentialAndAskpass(with: session, recorded: recorded)

        try await verifySigning(with: session, recorded: recorded)

        try await verifyEditor(with: session, recorded: recorded, in: editorDirectory)

        try await verifyNonInteractiveFlag()
    }

    /// 中继请求超时后，Swift 侧挂起的处理器任务立即被取消，且凭据入口静默退出以允许 Git 回退。
    @Test("超时立即取消挂起处理器并使凭据请求静默回退")
    func timeoutCancelsPendingHandler() async throws {
        let cancelledFlags = Mutex<[String: Bool]>([:])
        let (cancelEvents, cancelYield) = AsyncStream<String>.makeStream()

        let session = try LocalCallbackSession(
            host: "timeout-test",
            timeout: .milliseconds(120)
        ) { request in
            let latch = CancellationLatch()

            await withTaskCancellationHandler {
                await latch.waitUntilCancelled()
            } onCancel: {
                cancelledFlags.withLock { $0[request.id] = true }
                latch.cancel()
                cancelYield.yield(request.id)
            }

            return "unexpected-late-answer"
        }
        defer { session.close() }

        var cancelIterator = cancelEvents.makeAsyncIterator()

        // 触发 askpass 请求并等待 120 ms 超时，确认子进程非零退出且挂起任务被立即取消。
        let askpassResult = try await CommandExecutor.execute(
            executable: session.gitAskpass,
            processArguments: ["Password for 'https://example.com':"],
            environment: sessionEnvironment(for: session),
            acceptedExitCodes: [0, 1]
        )

        #expect(askpassResult.exitCode != 0)

        let firstCancelledID = await cancelIterator.next()

        #expect(firstCancelledID != nil)

        if let firstCancelledID {
            #expect(cancelledFlags.withLock { $0[firstCancelledID] ?? false })
        }

        // 再对同一超时会话发起 credential get，验证凭据入口超时后静默返回 0 以允许 Git 回退。
        let credentialInput = Data("protocol=https\nhost=github.com\npath=org/repo.git\n\n".utf8)

        let credentialResult = try await CommandExecutor.execute(
            executable: session.wrapper.path,
            processArguments: ["credential", "get"],
            environment: sessionEnvironment(for: session),
            input: credentialInput
        )

        #expect(credentialResult.exitCode == 0)
        #expect(credentialResult.standardOutput.isEmpty)

        let secondCancelledID = await cancelIterator.next()

        #expect(secondCancelledID != nil)
        #expect(secondCancelledID != firstCancelledID)

        if let secondCancelledID {
            #expect(cancelledFlags.withLock { $0[secondCancelledID] ?? false })
        }
    }

    /// 验证回环 TCP 中继拒绝重放请求、伪造令牌与未登记操作，同时放行不占一次性集合的心跳请求。
    @Test("拒绝伪造令牌、重放标识与未登记操作并支持心跳")
    func rejectsForgedTokenReplayedIDAndUnregisteredOperation() throws {
        let calls = Mutex(0)

        let session = try LocalCallbackSession(host: "security-test") { _ in
            calls.withLock { $0 += 1 }
            return "valid-answer"
        }
        defer { session.close() }

        // 首次携带合法令牌与新标识发起请求，确认被接受且处理器仅执行 1 次。
        let validResponse = try sendAskpassWireRequest(
            port: session.relay.port,
            token: session.relay.token,
            id: "req-once",
            operation: session.operation
        )

        #expect(validResponse.accepted)
        #expect(validResponse.value == "valid-answer")
        #expect(calls.withLock { $0 } == 1)

        // 使用相同标识重放请求，确认被中继拒绝且不重复触发处理器。
        let replayResponse = try sendAskpassWireRequest(
            port: session.relay.port,
            token: session.relay.token,
            id: "req-once",
            operation: session.operation
        )

        #expect(!replayResponse.accepted)
        #expect(replayResponse.value == nil)
        #expect(calls.withLock { $0 } == 1)

        // 使用伪造的 64 字符十六进制令牌发起请求，确认被拒绝。
        let forgedFill = session.relay.token.first == "f" ? "e" : "f"
        let forgedToken = String(repeating: forgedFill, count: 64)

        let forgedResponse = try sendAskpassWireRequest(
            port: session.relay.port,
            token: forgedToken,
            id: "req-forged",
            operation: session.operation
        )

        #expect(!forgedResponse.accepted)
        #expect(forgedResponse.value == nil)
        #expect(calls.withLock { $0 } == 1)

        // 向未登记的操作标识发起请求，确认被拒绝。
        let unregisteredResponse = try sendAskpassWireRequest(
            port: session.relay.port,
            token: session.relay.token,
            id: "req-unregistered",
            operation: "unregistered-operation"
        )

        #expect(!unregisteredResponse.accepted)
        #expect(unregisteredResponse.value == nil)
        #expect(calls.withLock { $0 } == 1)

        // 连续发送复用同一标识的心跳请求，确认返回空成功应答且不占用一次性请求集合。
        for _ in 0 ..< 2 {
            let heartbeat = try sendRelayWireRequest(
                port: session.relay.port,
                request: RelayWireRequest(
                    token: session.relay.token,
                    id: "heartbeat-reused-id",
                    operation: "",
                    kind: "heartbeat",
                    prompt: nil,
                    content: nil
                )
            )

            #expect(heartbeat.accepted)

            let heartbeatValue = try #require(heartbeat.value)
            #expect(heartbeatValue.isEmpty)
        }

        #expect(calls.withLock { $0 } == 1)
    }

    /// 五类回调中仅口令进入脱敏集合，用户名与编辑器正文原样保留，操作注销后立即清空。
    @Test("口令脱敏、用户名与编辑器豁免及注销清空")
    func secretRedactionAndUnregisterCleanup() async throws {
        let editorDirectory = try makeTemporaryDirectory(prefix: "spooky-cb-redact-")
        defer { try? FileManager.default.removeItem(at: editorDirectory) }

        let session = try LocalCallbackSession(host: "redaction-test") { request in
            Self.handleRedactionRequest(request)
        }
        defer { session.close() }

        // 依次触发全部五类回调，填充当前操作的敏感值快照。
        try await triggerAllCallbacksForRedaction(with: session, in: editorDirectory)

        // 核对仅 4 个口令进入敏感集合，用户名与编辑器正文均获豁免。
        let expectedSecrets = Set(
            ["cred-secret", "ask-secret", "ssh-secret", "sign-secret"]
                .map { Data($0.utf8) }
        )

        let recordedSecrets = Set(session.relay.sensitiveValues(for: session.operation))

        #expect(recordedSecrets == expectedSecrets)
        #expect(!recordedSecrets.contains(Data("octocat".utf8)))
        #expect(!recordedSecrets.contains(Data("alice".utf8)))
        #expect(!recordedSecrets.contains(Data("editor-visible".utf8)))

        // 校验逐字节流式输出与命令结果均仅将上述 4 个口令替换为 [REDACTED]。
        verifyOutputRedaction(for: session)

        // 注销操作后应立即清空内存中的敏感口令集合。
        session.relay.unregister(session.operation)
        #expect(session.relay.sensitiveValues(for: session.operation).isEmpty)
    }
}

// MARK: - Private

extension LocalCallbackRelayTests {
    /// 为全部五类回调端到端测试提供固定应答策略。
    private static func handleAllKindsRequest(_ request: RemoteCallbackRequest) -> String? {
        switch request.kind {
        case .credential:
            request.prompt == "get" ? "username=octocat\npassword=cred-secret\n" : ""

        case .askpass:
            "askpass-secret"

        case .sshAskpass:
            "ssh-secret"

        case .signing:
            request.prompt.contains("TESTKEY") ? "口令-signing-🔑" : "signing-secret"

        case .editor:
            request.prompt.contains("reject-edit") ? nil : "edited commit message\n"
        }
    }

    /// 为口令脱敏测试提供含口令、用户名与编辑器明文的应答。
    private static func handleRedactionRequest(_ request: RemoteCallbackRequest) -> String? {
        switch request.kind {
        case .credential:
            "username=octocat\npassword=cred-secret\n"

        case .askpass:
            request.prompt.lowercased().hasPrefix("username") ? "alice" : "ask-secret"

        case .sshAskpass:
            "ssh-secret"

        case .signing:
            "sign-secret"

        case .editor:
            "editor-visible"
        }
    }

    /// 验证 `credential`（`get`、`erase` 与忽略 `store`）、`askpass` 与 `sshAskpass`。
    private func verifyCredentialAndAskpass(
        with session: LocalCallbackSession,
        recorded: borrowing Mutex<[RemoteCallbackRequest]>
    ) async throws {
        // 核对 credential get：仅提取协议与主机路径，丢弃输入的密码字段并原样输出应答。
        let getInput = Data(
            "protocol=https\nhost=github.com\npath=org/repo.git\npassword=leaked\n\n".utf8
        )

        let getResult = try await CommandExecutor.execute(
            executable: session.wrapper.path,
            processArguments: ["credential", "get"],
            environment: sessionEnvironment(for: session),
            input: getInput
        )

        #expect(getResult.standardOutput == Data("username=octocat\npassword=cred-secret\n".utf8))

        let getRequest = try #require(recorded.withLock { $0.last })

        #expect(getRequest.kind == .credential)
        #expect(getRequest.prompt == "get")
        #expect(getRequest.content == "https://github.com/org/repo.git")
        #expect(getRequest.isInteractive)

        // 核对 credential erase：透传 erase 动作且标准输出为空。
        let eraseInput = Data("protocol=https\nhost=github.com\npath=org/repo.git\n\n".utf8)

        let eraseResult = try await CommandExecutor.execute(
            executable: session.wrapper.path,
            processArguments: ["credential", "erase"],
            environment: sessionEnvironment(for: session),
            input: eraseInput
        )

        #expect(eraseResult.exitCode == 0)
        #expect(eraseResult.standardOutput.isEmpty)

        let eraseRequest = try #require(recorded.withLock { $0.last })

        #expect(eraseRequest.kind == .credential)
        #expect(eraseRequest.prompt == "erase")

        // 核对 credential store：静默以退出码 0 结束且不触发处理器。
        let countBeforeStore = recorded.withLock { $0.count }

        let storeResult = try await CommandExecutor.execute(
            executable: session.wrapper.path,
            processArguments: ["credential", "store"],
            environment: sessionEnvironment(for: session),
            input: eraseInput
        )

        #expect(storeResult.exitCode == 0)
        #expect(recorded.withLock { $0.count } == countBeforeStore)

        // 核对 askpass（GIT_ASKPASS）与 sshAskpass（未设 SPOOKY_SIGNING）类别分派。
        let askpassResult = try await CommandExecutor.execute(
            executable: session.gitAskpass,
            processArguments: ["Password for 'https://github.com':"],
            environment: sessionEnvironment(for: session)
        )

        #expect(askpassResult.standardOutput == Data("askpass-secret\n".utf8))
        #expect(recorded.withLock { $0.last?.kind } == .askpass)

        let sshResult = try await CommandExecutor.execute(
            executable: session.askpass,
            processArguments: ["Enter passphrase for key '/tmp/id_ed25519':"],
            environment: sessionEnvironment(for: session)
        )

        #expect(sshResult.standardOutput == Data("ssh-secret\n".utf8))
        #expect(recorded.withLock { $0.last?.kind } == .sshAskpass)
    }

    /// 验证 `SPOOKY_SIGNING=1` 升级与 GPG loopback `--command-fd` 口令交付。
    private func verifySigning(
        with session: LocalCallbackSession,
        recorded: borrowing Mutex<[RemoteCallbackRequest]>
    ) async throws {
        // 设置 SPOOKY_SIGNING=1 时，sshAskpass 入口应升级为 signing 类别。
        let sshSigningResult = try await CommandExecutor.execute(
            executable: session.askpass,
            processArguments: ["Enter passphrase for signing key:"],
            environment: sessionEnvironment(for: session, extra: ["SPOOKY_SIGNING": "1"])
        )

        #expect(sshSigningResult.standardOutput == Data("signing-secret\n".utf8))
        #expect(recorded.withLock { $0.last?.kind } == .signing)

        // 在隔离仓库中配置模拟 loopback gpg，验证 USERID_HINT 透传与 --command-fd 口令交付。
        let repo = try TemporaryRepository()
        defer { repo.remove() }
        try await repo.initialize()

        let mockGpg = try installMockLoopbackGpg(in: repo.directory, expectedPassphrase: "口令-signing-🔑")

        _ = try await CommandExecutor.execute(
            executable: "/usr/bin/git",
            processArguments: ["-C", repo.directory.path, "config", "gpg.program", mockGpg.path]
        )

        let gpgEnvironment = sessionEnvironment(
            for: session,
            extra: [
                "SPOOKY_GIT_EXECUTABLE": "/usr/bin/git",
                "GIT_DIR": repo.directory.appendingPathComponent(".git").path,
                "GIT_CONFIG_GLOBAL": "/dev/null",
                "GIT_CONFIG_SYSTEM": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_PARAMETERS": nil,
                "GIT_CONFIG_COUNT": nil,
            ]
        )

        let gpgResult = try await CommandExecutor.execute(
            executable: session.gpg,
            processArguments: ["-bsau", "TESTKEY"],
            environment: gpgEnvironment
        )

        #expect(gpgResult.exitCode == 0)
        #expect(String(decoding: gpgResult.standardOutput, as: UTF8.self).contains("BEGIN PGP SIGNATURE"))

        let gpgRequest = try #require(recorded.withLock { $0.last })

        #expect(gpgRequest.kind == .signing)
        #expect(gpgRequest.prompt.contains("USERID_HINT"))
        #expect(gpgRequest.prompt.contains("TESTKEY"))
    }

    /// 验证 `editor` 回调的读取、覆写以及处理器取消时的原文件保护。
    private func verifyEditor(
        with session: LocalCallbackSession,
        recorded: borrowing Mutex<[RemoteCallbackRequest]>,
        in directory: URL
    ) async throws {
        // 处理器返回新文本时应覆写待编辑文件。
        let editFile = directory.appendingPathComponent("COMMIT_EDITMSG")
        try Data("initial commit message\n".utf8).write(to: editFile)

        let editResult = try await CommandExecutor.execute(
            executable: session.editor,
            processArguments: [editFile.path],
            environment: sessionEnvironment(for: session)
        )

        #expect(editResult.exitCode == 0)
        #expect(try Data(contentsOf: editFile) == Data("edited commit message\n".utf8))

        let editRequest = try #require(recorded.withLock { $0.last })

        #expect(editRequest.kind == .editor)
        #expect(editRequest.content == "initial commit message\n")

        // 处理器返回 nil 拒绝编辑时应以非零退出并保留原文件内容。
        let rejectFile = directory.appendingPathComponent("reject-edit-COMMIT_EDITMSG")
        try Data("protected content\n".utf8).write(to: rejectFile)

        let rejectResult = try await CommandExecutor.execute(
            executable: session.editor,
            processArguments: [rejectFile.path],
            environment: sessionEnvironment(for: session),
            acceptedExitCodes: [0, 1]
        )

        #expect(rejectResult.exitCode != 0)
        #expect(try Data(contentsOf: rejectFile) == Data("protected content\n".utf8))
    }

    /// 验证 `allowsInteraction: false` 会通过中继准确传给请求对象的 `isInteractive` 字段。
    private func verifyNonInteractiveFlag() async throws {
        let captured = Mutex<[Bool]>([])

        let quietSession = try LocalCallbackSession(
            host: "quiet-test",
            allowsInteraction: false
        ) { request in
            captured.withLock { $0.append(request.isInteractive) }
            return "cached-secret"
        }
        defer { quietSession.close() }

        let result = try await CommandExecutor.execute(
            executable: quietSession.gitAskpass,
            processArguments: ["Password for 'https://example.com':"],
            environment: sessionEnvironment(for: quietSession)
        )

        #expect(result.exitCode == 0)
        #expect(captured.withLock { $0 } == [false])
    }

    /// 依次触发五类回调（含 askpass 用户名与密码）以填充操作对应的脱敏集合。
    private func triggerAllCallbacksForRedaction(
        with session: LocalCallbackSession,
        in directory: URL
    ) async throws {
        // 1. credential（返回用户名与密码，仅密码进入脱敏集合）。
        let credInput = Data("protocol=https\nhost=github.com\npath=org/repo.git\n\n".utf8)

        _ = try await CommandExecutor.execute(
            executable: session.wrapper.path,
            processArguments: ["credential", "get"],
            environment: sessionEnvironment(for: session),
            input: credInput
        )

        // 2. askpass（依次触发用户名豁免提示与密码脱敏提示）。
        _ = try await CommandExecutor.execute(
            executable: session.gitAskpass,
            processArguments: ["Username for 'https://github.com':"],
            environment: sessionEnvironment(for: session)
        )

        _ = try await CommandExecutor.execute(
            executable: session.gitAskpass,
            processArguments: ["Password for 'https://github.com':"],
            environment: sessionEnvironment(for: session)
        )

        // 3. sshAskpass 与 4. signing（经 SPOOKY_SIGNING=1 升级），口令均进入脱敏集合。
        _ = try await CommandExecutor.execute(
            executable: session.askpass,
            processArguments: ["Enter passphrase for key '/tmp/id_ed25519':"],
            environment: sessionEnvironment(for: session)
        )

        _ = try await CommandExecutor.execute(
            executable: session.askpass,
            processArguments: ["Enter passphrase for signing key:"],
            environment: sessionEnvironment(for: session, extra: ["SPOOKY_SIGNING": "1"])
        )

        // 5. editor 返回值属于明文正文，不应纳入脱敏集合。
        let editorFile = directory.appendingPathComponent("REDACT_EDITMSG")
        try Data("draft\n".utf8).write(to: editorFile)

        _ = try await CommandExecutor.execute(
            executable: session.editor,
            processArguments: [editorFile.path],
            environment: sessionEnvironment(for: session)
        )
    }

    /// 校验流式输出与最终命令结果都只替换 4 个口令而保留用户名与编辑器明文。
    private func verifyOutputRedaction(for session: LocalCallbackSession) {
        let operation = session.operation
        let relay = session.relay
        let captured = Mutex(Data())

        let redactor = RemoteOutputRedactor(
            arguments: [],
            values: { relay.sensitiveValues(for: operation) },
            output: { event in
                if case .standardError(let chunk) = event {
                    captured.withLock { $0.append(chunk) }
                }
            }
        )

        let rawText =
            "user=octocat alice cred=cred-secret ask=ask-secret "
                + "ssh=ssh-secret sign=sign-secret note=editor-visible\n"

        let expectedText =
            "user=octocat alice cred=[REDACTED] ask=[REDACTED] "
                + "ssh=[REDACTED] sign=[REDACTED] note=editor-visible\n"

        let rawData = Data(rawText.utf8)
        let expectedData = Data(expectedText.utf8)

        for byte in rawData {
            redactor.receive(.standardError(Data([byte])))
        }

        redactor.finish()
        #expect(captured.withLock { $0 } == expectedData)

        let rawResult = GitCommandResult(
            arguments: ["fetch"],
            standardOutput: rawData,
            standardError: rawData,
            terminationStatus: .exited(1),
            isCancelled: false
        )

        let redactedResult = redactor.result(rawResult)

        #expect(redactedResult.standardOutput == expectedData)
        #expect(redactedResult.standardError == expectedData)
    }

    /// 在指定目录安装模拟 loopback `gpg` 脚本，校验参数、`--command-fd` 口令并输出签名块。
    private func installMockLoopbackGpg(
        in directory: URL,
        expectedPassphrase: String
    ) throws -> URL {
        let scriptURL = directory.appendingPathComponent("mock-gpg")
        let expectedHex = Data(expectedPassphrase.utf8).map { String(format: "%02x", $0) }.joined()

        let script = """
            #!/usr/bin/perl
            use strict;
            use warnings;
            use IO::Handle;

            STDERR->autoflush(1);

            my $cmd_fd;
            my $loopback = 0;

            for (my $i = 0; $i < @ARGV; $i++) {
                if ($ARGV[$i] eq '--pinentry-mode' && $i + 1 < @ARGV && $ARGV[$i + 1] eq 'loopback') {
                    $loopback = 1;
                } elsif ($ARGV[$i] eq '--command-fd' && $i + 1 < @ARGV) {
                    $cmd_fd = $ARGV[$i + 1];
                }
            }

            die "missing loopback or command-fd" unless $loopback && defined($cmd_fd);

            print STDERR "[GNUPG:] USERID_HINT USERID_HINT-TESTKEY Tester <test\\@example.com>\\n";
            print STDERR "[GNUPG:] GET_HIDDEN passphrase.enter\\n";

            open(my $fh, "<&=", int($cmd_fd)) or die "cannot open command-fd: $!";
            my $line = <$fh>;
            close($fh);

            defined($line) or die "empty passphrase";
            $line =~ s/\\r?\\n\\z//;
            my $actual_hex = unpack("H*", $line);
            die "passphrase mismatch" unless $actual_hex eq '\(expectedHex)';

            print STDOUT "-----BEGIN PGP SIGNATURE-----\\nmock-signature\\n-----END PGP SIGNATURE-----\\n";
            """

        try Data(script.utf8).write(to: scriptURL)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: scriptURL.path)
        return scriptURL
    }

    /// 构造带 `SPOOKY_SESSION` 与 `SPOOKY_OPERATION` 的隔离测试子进程环境。
    private func sessionEnvironment(
        for session: LocalCallbackSession,
        extra: [String: String?] = [:]
    ) -> ProcessEnvironment {
        ProcessEnvironment.inherit
            .updating([
                "SPOOKY_SESSION": session.directory.path,
                "SPOOKY_OPERATION": session.operation,
                "SPOOKY_SIGNING": nil,
            ])
            .updating(extra)
    }

    /// 创建用于存放编辑器或临时输入文件的独占临时目录。
    private func makeTemporaryDirectory(prefix: String) throws -> URL {
        let directory = FileManager.default.temporaryDirectory
            .appendingPathComponent(prefix + UUID().uuidString.lowercased())

        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: false)
        return directory
    }

    /// 发送一条固定类型的 `askpass` 线缆请求以测试令牌、防重放与操作校验。
    private func sendAskpassWireRequest(
        port: UInt16,
        token: String,
        id: String,
        operation: String
    ) throws -> RelayWireResponse {
        try sendRelayWireRequest(
            port: port,
            request: RelayWireRequest(
                token: token,
                id: id,
                operation: operation,
                kind: "askpass",
                prompt: "Password:",
                content: nil
            )
        )
    }

    /// 使用 Darwin POSIX TCP 客户端直连 `127.0.0.1` 回环中继发送单行 JSON 请求并解析应答。
    private func sendRelayWireRequest(
        port: UInt16,
        request: RelayWireRequest
    ) throws -> RelayWireResponse {
        // 建立屏蔽 SIGPIPE 与带超时的回环 TCP 连接。
        let socketFD = Darwin.socket(AF_INET, SOCK_STREAM, 0)
        try #require(socketFD >= 0)
        defer { Darwin.close(socketFD) }

        var noSigPipe: Int32 = 1
        var timeout = timeval(tv_sec: 5, tv_usec: 0)

        setsockopt(socketFD, SOL_SOCKET, SO_NOSIGPIPE, &noSigPipe, socklen_t(MemoryLayout<Int32>.size))
        setsockopt(socketFD, SOL_SOCKET, SO_RCVTIMEO, &timeout, socklen_t(MemoryLayout<timeval>.size))
        setsockopt(socketFD, SOL_SOCKET, SO_SNDTIMEO, &timeout, socklen_t(MemoryLayout<timeval>.size))

        var address = sockaddr_in()
        address.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        address.sin_family = sa_family_t(AF_INET)
        address.sin_port = port.bigEndian
        address.sin_addr = in_addr(s_addr: UInt32(0x7F00_0001).bigEndian)

        let connected = withUnsafePointer(to: &address) { pointer in
            pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) { sockAddr in
                Darwin.connect(socketFD, sockAddr, socklen_t(MemoryLayout<sockaddr_in>.size))
            }
        }

        try #require(connected == 0)

        // 发送换行结尾的 JSON 请求并读取单行 JSON 应答。
        var payload = try JSONEncoder().encode(request)
        payload.append(10)
        try writeAllBytes(payload, to: socketFD)

        let line = try readResponseLine(from: socketFD)
        return try JSONDecoder().decode(RelayWireResponse.self, from: line)
    }

    /// 将完整请求字节写入已连接的 TCP 套接字。
    private func writeAllBytes(_ data: Data, to descriptor: Int32) throws {
        try data.withUnsafeBytes { rawBuffer in
            guard let baseAddress = rawBuffer.baseAddress else {
                return
            }

            var sent = 0

            while sent < rawBuffer.count {
                let written = Darwin.write(descriptor, baseAddress.advanced(by: sent), rawBuffer.count - sent)
                try #require(written > 0)
                sent += written
            }
        }
    }

    /// 从 TCP 套接字读取单行换行符结尾的 JSON 应答报文。
    private func readResponseLine(from descriptor: Int32) throws -> Data {
        var buffer = Data()
        var chunk = [UInt8](repeating: 0, count: 1024)

        while true {
            let count = Darwin.read(descriptor, &chunk, chunk.count)
            try #require(count >= 0)

            if count == 0 {
                break
            }

            buffer.append(contentsOf: chunk.prefix(count))

            if buffer.last == 10 {
                break
            }
        }

        return buffer
    }
}

// MARK: - RelayWireRequest

/// 发送至本地回环 TCP 中继的单行 JSON 请求载荷。
private struct RelayWireRequest: Encodable {
    /// 64 字符十六进制随机会话令牌（256 位随机数）。
    let token: String

    /// 请求防重放唯一标识。
    let id: String

    /// 发起请求的关联操作标识。
    let operation: String

    /// 回调请求类别。
    let kind: String

    /// 可选提示文本。
    let prompt: String?

    /// 可选附带正文或地址。
    let content: String?
}

// MARK: - RelayWireResponse

/// 从本地回环 TCP 中继读取的单行 JSON 应答载荷。
private struct RelayWireResponse: Decodable {
    /// 请求是否被中继接受并应答。
    let accepted: Bool

    /// 应答成功时返回的值；拒绝时为 `nil`。
    let value: String?
}

// MARK: - CancellationLatch

/// 无竞态的任务取消等待栓，替代轮询与固定延时等待中继超时取消。
private final class CancellationLatch: Sendable {
    /// 受互斥锁保护的取消标志与挂起 continuation。
    private struct State {
        /// 是否已收到取消信号。
        var isCancelled = false

        /// 正在挂起等待取消的 continuation。
        var continuation: CheckedContinuation<Void, Never>?
    }

    /// 内部并发状态锁。
    private let state = Mutex(State())

    /// 挂起当前任务直到调用 ``cancel()``；若此前已取消则立即返回。
    func waitUntilCancelled() async {
        await withCheckedContinuation { continuation in
            let alreadyCancelled = state.withLock { current -> Bool in
                if current.isCancelled {
                    return true
                }

                current.continuation = continuation
                return false
            }

            if alreadyCancelled {
                continuation.resume()
            }
        }
    }

    /// 标记已取消并唤醒当前正在挂起的等待者。
    func cancel() {
        let pending = state.withLock { current -> CheckedContinuation<Void, Never>? in
            current.isCancelled = true
            let continuation = current.continuation
            current.continuation = nil
            return continuation
        }

        pending?.resume()
    }
}
