import Darwin
import Foundation
import Synchronization
import TestSupport

// MARK: - GatedAppcastOutcome

/// 通过 `ProcessGate` 在 `sign_update` 阶段暂停 `appcast.sh` 后的确定性观测结果。
struct GatedAppcastOutcome: Sendable {
    /// 脚本退出码；若被未捕获信号直接终止则为 `-1`。
    let status: Int32

    /// 标准错误输出。
    let error: String

    /// 脚本是否实际到达 `sign_update` 闸门；在入口门禁或前序阶段提前退出时为 `false`。
    let arrivedAtSignUpdate: Bool

    /// 脚本运行期间创建的暂存目录路径（若未到达 `sign_update` 或未能观测则为 `nil`）。
    let stagingDirectoryPath: String?

    /// 脚本退出后该暂存目录是否仍然残留在磁盘上。
    let stagingStillExists: Bool
}

// MARK: - AppcastStubEnv

/// 隔离 `scripts/release/appcast.sh` 与 `scripts/bundle/bundle.sh` 测试现场：含真实单架构 Mach-O 假 App 与桩 Sparkle 工具。
struct AppcastStubEnv: Sendable {
    /// 测试独占临时根目录。
    let root: URL

    /// 隔离仓库工作区根目录。
    let workRoot: URL

    /// 桩 Sparkle 工具目录（经 `SPOOKY_SPARKLE_TOOLS` 注入）。
    let sparkleToolsDir: URL

    /// 桩工具调用日志文件。
    let logFile: URL

    /// 预编译的单架构极简 Mach-O 二进制缓存（键为 `arm64` / `x86_64`）。
    private let stubBinaries: [String: URL]

    /// 构造隔离临时工作区、拷贝真实脚本与更新说明夹具、编译极简双架构 Mach-O 并安装 Sparkle 工具桩。
    init() async throws {
        root = FileManager.default.temporaryDirectory
            .appending(path: "spooky-appcast-script-test-\(UUID().uuidString)", directoryHint: .isDirectory)
        workRoot = root.appending(path: "work", directoryHint: .isDirectory)
        sparkleToolsDir = root.appending(path: "sparkle-tools", directoryHint: .isDirectory)
        logFile = root.appending(path: "stub.log")

        do {
            try FileManager.default.createDirectory(at: sparkleToolsDir, withIntermediateDirectories: true)
            try Data().write(to: logFile)
            try Self.populateWorkspace(at: workRoot)
            try Self.installSparkleStubs(into: sparkleToolsDir)
            stubBinaries = try await Self.compileStubBinaries(in: root)
        } catch {
            try? FileManager.default.removeItem(at: root)
            throw error
        }
    }

    /// 清理测试临时目录。
    func cleanup() {
        try? FileManager.default.removeItem(at: root)
    }

    /// 读取并清空当前桩工具调用日志。
    func consumeLog() throws -> String {
        let content = try String(contentsOf: logFile, encoding: .utf8)
        try Data().write(to: logFile)
        return content
    }

    /// 组装包含真实单架构 Mach-O 二进制与指定 `Info.plist` 的最小 `.app` 目录。
    func makeApp(
        name: String,
        arch: String,
        version: String,
        build: String,
        feedURL: String
    ) throws -> URL {
        let appURL = workRoot.appending(path: "apps/\(name)/Spooky.app", directoryHint: .isDirectory)

        return try makeApp(
            at: appURL,
            arch: arch,
            version: version,
            build: build,
            feedURL: feedURL
        )
    }

    /// 在指定路径组装包含真实单架构 Mach-O 二进制与指定 `Info.plist` 的最小 `.app` 目录。
    func makeApp(
        at appURL: URL,
        arch: String,
        version: String,
        build: String,
        feedURL: String
    ) throws -> URL {
        let macOSDir = appURL.appending(path: "Contents/MacOS", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: macOSDir, withIntermediateDirectories: true)

        guard let sourceBinary = stubBinaries[arch] else {
            throw FixtureError(message: "未找到架构 \(arch) 的桩可执行文件")
        }

        let targetBinary = macOSDir.appending(path: "Spooky")
        try FileManager.default.copyItem(at: sourceBinary, to: targetBinary)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: targetBinary.path)

        let plist: [String: Any] = [
            "CFBundleExecutable": "Spooky",
            "CFBundleIdentifier": "com.rakuyo.spooky",
            "CFBundleShortVersionString": version,
            "CFBundleVersion": build,
            "SUFeedURL": feedURL,
        ]
        let plistData = try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
        try plistData.write(to: appURL.appending(path: "Contents/Info.plist"))

        return appURL
    }

    /// 写出用于测试历史合成与跨架构门禁的上一份更新清单 XML。
    func writePreviousFeed(
        named name: String,
        downloadFile: String,
        hardwareRequirement: String?,
        description: String? = nil
    ) throws -> URL {
        let dir = workRoot.appending(path: "previous-feeds", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)

        let requirementTag = hardwareRequirement.map {
            "            <sparkle:hardwareRequirements>\($0)</sparkle:hardwareRequirements>\n"
        } ?? ""

        let descriptionTag = description.map {
            "            <description xml:lang=\"en\" sparkle:format=\"markdown\"><![CDATA[\($0)]]></description>\n"
        } ?? ""

        let xml = """
            <?xml version="1.0" standalone="yes"?>
            <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
                <channel>
                    <title>Spooky</title>
                    <item>
                        <title>1.7.0</title>
                        <sparkle:version>23</sparkle:version>
                        <sparkle:shortVersionString>1.7.0</sparkle:shortVersionString>
            \(requirementTag)\(
            descriptionTag
            )            <enclosure url="https://github.com/rakuyoMo/Spooky/releases/download/v1.7.0/\(
            downloadFile
            )" length="100" type="application/octet-stream" sparkle:edSignature="c3RhYmxl"></enclosure>
                    </item>
                </channel>
            </rss>
            """

        let url = dir.appending(path: name)
        try Data(xml.utf8).write(to: url)
        return url
    }

    /// 将任意原始 XML 文本写入隔离工作区的 `previous-feeds` 目录，用于测试边界与畸形清单。
    func writeRawPreviousFeed(named name: String, content: String) throws -> URL {
        let dir = workRoot.appending(path: "previous-feeds", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)

        let url = dir.appending(path: name)
        try Data(content.utf8).write(to: url)
        return url
    }

    /// 在隔离工作区运行真实 `scripts/release/appcast.sh`，支持注入额外环境变量控制桩行为。
    func runAppcast(
        _ arguments: [String],
        extraEnvironment: [String: String] = [:]
    ) async throws -> CommandResult {
        let script = workRoot.appending(path: "scripts/release/appcast.sh").path

        var environment: [String: String] = [
            "SPARKLE_PRIVATE_KEY": "stub-ed25519-key",
            "SPOOKY_SPARKLE_TOOLS": sparkleToolsDir.path,
            "STUB_LOG": logFile.path,
        ]

        for (key, value) in extraEnvironment {
            environment[key] = value
        }

        return try await ReleaseFixture.run(
            "/bin/bash",
            [script] + arguments,
            in: workRoot,
            environment: environment
        )
    }

    /// 运行真实 `scripts/release/appcast.sh`，经 `ProcessGate` 在 `sign_update` 桩报到时执行回调，随后放行并等待退出；
    /// 若脚本在到达 `sign_update` 前已提前退出，则立即取消闸门等待并返回退出结果，避免无写端死锁。
    func runAppcastPausingAtSignUpdate(
        _ arguments: [String],
        extraEnvironment: [String: String] = [:],
        onArrival: @Sendable (Int32) throws -> Void = { _ in }
    ) async throws -> GatedAppcastOutcome {
        let gateDir = root.appending(
            path: "sign-update-gate-\(UUID().uuidString)",
            directoryHint: .isDirectory
        )
        try FileManager.default.createDirectory(at: gateDir, withIntermediateDirectories: true)

        let gate = try ProcessGate(in: gateDir, name: "sign-update")
        let stagingRecord = gateDir.appending(path: "staging-dir.txt")
        let script = workRoot.appending(path: "scripts/release/appcast.sh").path

        var environment = ProcessInfo.processInfo.environment
        environment["GIT_CONFIG_GLOBAL"] = "/dev/null"
        environment["GIT_CONFIG_SYSTEM"] = "/dev/null"
        environment["GIT_CONFIG_NOSYSTEM"] = "1"
        environment["GIT_CONFIG_PARAMETERS"] = nil
        environment["GIT_CONFIG_COUNT"] = nil
        environment["SPARKLE_PRIVATE_KEY"] = "stub-ed25519-key"
        environment["SPOOKY_SPARKLE_TOOLS"] = sparkleToolsDir.path
        environment["STUB_LOG"] = logFile.path
        environment["STUB_SIGN_UPDATE_GATE"] = gate.command
        environment["STUB_SIGN_UPDATE_STAGING_RECORD"] = stagingRecord.path

        for (key, value) in extraEnvironment {
            environment[key] = value
        }

        let (process, exitSignal) = try Self.launchAppcastProcess(
            script: script,
            arguments: arguments,
            workDirectory: workRoot,
            environment: environment
        )

        return try await Self.awaitGatedAppcast(
            process: process,
            exitSignal: exitSignal,
            gate: gate,
            stagingRecord: stagingRecord,
            onArrival: onArrival
        )
    }

    /// 在隔离工作区运行真实 `scripts/bundle/bundle.sh`（用于参数校验负向用例）。
    func runBundle(_ arguments: [String]) async throws -> CommandResult {
        let script = workRoot.appending(path: "scripts/bundle/bundle.sh").path

        return try await ReleaseFixture.run("/bin/bash", [script] + arguments, in: workRoot)
    }
}

// MARK: - AppcastStubEnv Fixtures

extension AppcastStubEnv {
    /// 支持任务取消的一次性异步结果信号，用于让 `ProcessGate.arrival()` 与子进程提前退出安全竞速，
    /// 并提供不受任务取消中断的收尾等待入口。
    private final class AsyncSignal<Value: Sendable>: Sendable {
        /// 单个等待结果的任务标识与续体。
        private struct Waiter {
            /// 等待任务的唯一标识。
            let id: UUID

            /// 等待唤醒的续体；被取消时以 `nil` 唤醒。
            let continuation: CheckedContinuation<Value?, Never>
        }

        /// 进入等待队列时的判定动作。
        private enum WaitAction {
            /// 信号已完成，直接唤醒。
            case resolved(Value)

            /// 当前等待已取消，直接以 `nil` 唤醒。
            case cancelled

            /// 已挂起进入队列等待结果。
            case suspended
        }

        /// 信号状态：已产出值、预注册、可取消等待队列与不可取消等待队列。
        private struct State {
            /// 信号完成后的最终值。
            var value: Value?

            /// 已登记但尚未进入等待队列的任务标识。
            var registered: Set<UUID> = []

            /// 进入等待队列前即被取消的任务标识。
            var cancelledBeforeWait: Set<UUID> = []

            /// 挂起等待中的可取消任务队列。
            var waiters: [Waiter] = []

            /// 挂起等待中的不可取消任务队列。
            var uninterruptedWaiters: [CheckedContinuation<Value, Never>] = []
        }

        /// 并发保护锁。
        private let state = Mutex(State())

        /// 写入一次性结果并唤醒所有当前等待者（含可取消与不可取消等待队列）。
        func resolve(_ value: Value) {
            let pending: (cancellable: [Waiter], uninterrupted: [CheckedContinuation<Value, Never>]) =
                state.withLock { state in
                    guard state.value == nil else {
                        return ([], [])
                    }

                    state.value = value
                    let waiters = state.waiters
                    let uninterruptedWaiters = state.uninterruptedWaiters
                    state.waiters.removeAll()
                    state.uninterruptedWaiters.removeAll()
                    state.registered.removeAll()
                    state.cancelledBeforeWait.removeAll()
                    return (waiters, uninterruptedWaiters)
                }

            for waiter in pending.cancellable {
                waiter.continuation.resume(returning: value)
            }

            for continuation in pending.uninterrupted {
                continuation.resume(returning: value)
            }
        }

        /// 等待结果；若所在任务被取消则立即返回 `nil`。
        func wait() async -> Value? {
            let waiterID = UUID()

            let immediateValue = state.withLock { state -> Value? in
                if let value = state.value {
                    return value
                }

                state.registered.insert(waiterID)
                return nil
            }

            if let immediateValue {
                return immediateValue
            }

            return await withTaskCancellationHandler {
                await withCheckedContinuation { continuation in
                    let action = state.withLock { state -> WaitAction in
                        state.registered.remove(waiterID)

                        if let value = state.value {
                            state.cancelledBeforeWait.remove(waiterID)
                            return .resolved(value)
                        }

                        if state.cancelledBeforeWait.remove(waiterID) != nil || Task.isCancelled {
                            return .cancelled
                        }

                        state.waiters.append(Waiter(id: waiterID, continuation: continuation))
                        return .suspended
                    }

                    switch action {
                    case .resolved(let value):
                        continuation.resume(returning: value)
                    case .cancelled:
                        continuation.resume(returning: nil)
                    case .suspended:
                        break
                    }
                }
            } onCancel: {
                let cancelled = state.withLock { state -> CheckedContinuation<Value?, Never>? in
                    if state.registered.remove(waiterID) != nil {
                        state.cancelledBeforeWait.insert(waiterID)
                        return nil
                    }

                    guard let index = state.waiters.firstIndex(where: { $0.id == waiterID }) else {
                        return nil
                    }

                    return state.waiters.remove(at: index).continuation
                }

                cancelled?.resume(returning: nil)
            }
        }

        /// 持续等待直至信号产出结果，不受所在任务取消状态中断，用于子进程收尾与管道排空。
        func waitUninterrupted() async -> Value {
            let immediateValue = state.withLock { $0.value }

            if let immediateValue {
                return immediateValue
            }

            return await withCheckedContinuation { continuation in
                let resolvedValue = state.withLock { state -> Value? in
                    if let value = state.value {
                        return value
                    }

                    state.uninterruptedWaiters.append(continuation)
                    return nil
                }

                if let resolvedValue {
                    continuation.resume(returning: resolvedValue)
                }
            }
        }
    }

    /// `ProcessGate.arrival()` 与子进程提前终止的竞速结果。
    private enum GateRaceEvent: Sendable {
        /// 桩脚本已在 `sign_update` 闸门报到并暂停。
        case arrived

        /// 脚本在到达 `sign_update` 之前已退出。
        case exited(CommandResult)

        /// 当前等待分支因另一分支胜出或外层任务取消而被取消。
        case cancelled
    }

    /// `generate_appcast` 桩脚本：按 Sparkle 2.10.0 行为从 `SUFeedURL` 推导输出文件名，
    /// 并在可执行文件为 `arm64` 时写出 `<sparkle:hardwareRequirements>arm64</sparkle:hardwareRequirements>`。
    private static let generateAppcastStubScript = """
        #!/bin/bash
        set -euo pipefail
        echo "generate_appcast $*" >> "$STUB_LOG"

        channel=""
        prefix=""
        updates_dir=""

        while [[ $# -gt 0 ]]; do
            case "$1" in
                --channel=*)
                    channel="${1#--channel=}"
                    shift
                    ;;
                --download-url-prefix)
                    prefix="$2"
                    shift 2
                    ;;
                --full-release-notes-url | --link | --maximum-deltas)
                    shift 2
                    ;;
                --account=* | --ed-key-file=*)
                    shift
                    ;;
                *)
                    updates_dir="$1"
                    shift
                    ;;
            esac
        done

        if [[ -n "${STUB_GENERATE_APPCAST_STAGING_RECORD:-}" ]]; then
            dirname "$updates_dir" > "$STUB_GENERATE_APPCAST_STAGING_RECORD"
        fi

        if [[ -n "${STUB_GENERATE_APPCAST_PID_RECORD:-}" ]]; then
            echo "$PPID" > "$STUB_GENERATE_APPCAST_PID_RECORD"
        fi

        if [[ -n "${STUB_GENERATE_APPCAST_GATE:-}" ]]; then
            eval "$STUB_GENERATE_APPCAST_GATE"
        fi

        zip_file="$(find "$updates_dir" -maxdepth 1 -name '*.zip' -print | head -n 1)"
        zip_name="$(basename "$zip_file")"
        version="${zip_name#Spooky-}"
        version="${version%-arm64.zip}"
        version="${version%-x86_64.zip}"

        extract_dir="$(mktemp -d)"
        trap 'rm -rf "$extract_dir"' EXIT
        ditto -x -k "$zip_file" "$extract_dir"

        app_plist="$extract_dir/Spooky.app/Contents/Info.plist"
        app_binary="$extract_dir/Spooky.app/Contents/MacOS/Spooky"
        feed_url="$(/usr/libexec/PlistBuddy -c 'Print :SUFeedURL' "$app_plist" 2>/dev/null || true)"
        build_version="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleVersion' "$app_plist" 2>/dev/null || echo 25)"

        feed_path_only="${feed_url%%[?#]*}"
        output_feed_name="${feed_path_only##*/}"

        if [[ -z "$output_feed_name" || "$output_feed_name" == *.php ]]; then
            output_feed_name="appcast.xml"
        fi

        channel_xml=""
        if [[ -n "$channel" ]]; then
            channel_xml="            <sparkle:channel>${channel}</sparkle:channel>"
        fi

        hardware_xml=""
        binary_archs="$(lipo -archs "$app_binary" 2>/dev/null || true)"
        if [[ "$binary_archs" == "arm64" ]]; then
            hardware_xml="            <sparkle:hardwareRequirements>arm64</sparkle:hardwareRequirements>"
        fi

        cat > "$updates_dir/$output_feed_name" <<EOF
        <?xml version="1.0" standalone="yes"?>
        <rss xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle" version="2.0">
            <channel>
                <title>Spooky</title>
                <item>
                    <title>${version}</title>
        ${channel_xml}
                    <sparkle:version>${build_version}</sparkle:version>
                    <sparkle:shortVersionString>${version}</sparkle:shortVersionString>
        ${hardware_xml}
                    <enclosure url="${prefix}${zip_name}" length="128"
                        type="application/octet-stream" sparkle:edSignature="c3R1Yg=="></enclosure>
                </item>
            </channel>
        </rss>
        EOF
        """

    /// `sign_update` 桩脚本：校验清单存在后附加签名标记，并支持通过环境变量注入失败或 `ProcessGate` 同步。
    private static let signUpdateStubScript = """
        #!/bin/bash
        set -euo pipefail
        echo "sign_update $*" >> "$STUB_LOG"

        feed_path="${@: -1}"

        if [[ ! -f "$feed_path" ]]; then
            echo "错误：待签名清单不存在：${feed_path}" >&2
            exit 1
        fi

        if [[ -n "${STUB_SIGN_UPDATE_STAGING_RECORD:-}" ]]; then
            dirname "$(dirname "$feed_path")" > "$STUB_SIGN_UPDATE_STAGING_RECORD"
        fi

        if [[ -n "${STUB_SIGN_UPDATE_GATE:-}" ]]; then
            eval "$STUB_SIGN_UPDATE_GATE"
        fi

        if [[ "${STUB_SIGN_UPDATE_FAIL:-0}" == "1" ]]; then
            echo "错误：桩 sign_update 注入失败" >&2
            exit 1
        fi

        printf '\\n<!-- signed-by-stub -->\\n' >> "$feed_path"
        """

    /// 启动 `appcast.sh` 子进程并并发排空标准输出与标准错误管道，返回进程句柄与退出结果信号。
    private static func launchAppcastProcess(
        script: String,
        arguments: [String],
        workDirectory: URL,
        environment: [String: String]
    ) throws -> (process: Process, exitSignal: AsyncSignal<CommandResult>) {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/bash")
        process.arguments = [script] + arguments
        process.currentDirectoryURL = workDirectory
        process.environment = environment
        process.standardInput = FileHandle.nullDevice

        let outPipe = Pipe()
        let errPipe = Pipe()
        process.standardOutput = outPipe
        process.standardError = errPipe

        let stdoutBox = Mutex(Data())
        let stderrBox = Mutex(Data())
        let completionGroup = DispatchGroup()
        let exitSignal = AsyncSignal<CommandResult>()

        // 先配平进程退出与双管道排空三个参与者，避免快速退出时提前触发完成通知。
        completionGroup.enter()
        completionGroup.enter()
        completionGroup.enter()

        process.terminationHandler = { _ in
            completionGroup.leave()
        }

        do {
            try process.run()
        } catch {
            process.terminationHandler = nil
            completionGroup.leave()
            completionGroup.leave()
            completionGroup.leave()
            throw error
        }

        DispatchQueue.global(qos: .userInitiated).async {
            let data = outPipe.fileHandleForReading.readDataToEndOfFile()
            stdoutBox.withLock { $0 = data }
            completionGroup.leave()
        }

        DispatchQueue.global(qos: .userInitiated).async {
            let data = errPipe.fileHandleForReading.readDataToEndOfFile()
            stderrBox.withLock { $0 = data }
            completionGroup.leave()
        }

        completionGroup.notify(queue: .global(qos: .userInitiated)) {
            let status: Int32 = process.terminationReason == .exit ? process.terminationStatus : -1
            let result = CommandResult(
                status: status,
                output: String(decoding: stdoutBox.withLock { $0 }, as: UTF8.self),
                error: String(decoding: stderrBox.withLock { $0 }, as: UTF8.self)
            )
            exitSignal.resolve(result)
        }

        return (process, exitSignal)
    }

    /// 让 `ProcessGate.arrival()` 与子进程提前退出竞速：若成功报到则执行回调、放行闸门并等待进程收尾。
    private static func awaitGatedAppcast(
        process: Process,
        exitSignal: AsyncSignal<CommandResult>,
        gate: ProcessGate,
        stagingRecord: URL,
        onArrival: @Sendable (Int32) throws -> Void
    ) async throws -> GatedAppcastOutcome {
        let firstEvent = await raceGateArrivalAndExit(gate: gate, exitSignal: exitSignal)

        switch firstEvent {
        case .exited(let result):
            return GatedAppcastOutcome(
                status: result.status,
                error: result.error,
                arrivedAtSignUpdate: false,
                stagingDirectoryPath: nil,
                stagingStillExists: false
            )

        case .cancelled:
            kill(process.processIdentifier, SIGTERM)
            gate.release()
            _ = await exitSignal.waitUninterrupted()
            throw CancellationError()

        case .arrived:
            let stagingPath = (try? String(contentsOf: stagingRecord, encoding: .utf8))?
                .trimmingCharacters(in: .whitespacesAndNewlines)

            var callbackError: (any Error)?

            do {
                try onArrival(process.processIdentifier)
            } catch {
                callbackError = error
                kill(process.processIdentifier, SIGTERM)
            }

            // 无论回调是否抛出错误或外层任务是否已取消，都放行闸门并等待进程彻底退出，防止残留孤儿脚本。
            gate.release()
            let result = await exitSignal.waitUninterrupted()

            if let callbackError {
                throw callbackError
            }

            let stagingStillExists = stagingPath.map { FileManager.default.fileExists(atPath: $0) } ?? false

            if let stagingPath, stagingStillExists {
                try? FileManager.default.removeItem(atPath: stagingPath)
            }

            return GatedAppcastOutcome(
                status: result.status,
                error: result.error,
                arrivedAtSignUpdate: true,
                stagingDirectoryPath: stagingPath,
                stagingStillExists: stagingStillExists
            )
        }
    }

    /// 用结构化并发竞速 `ProcessGate.arrival()` 与子进程退出信号，任一方完成即取消另一方。
    private static func raceGateArrivalAndExit(
        gate: ProcessGate,
        exitSignal: AsyncSignal<CommandResult>
    ) async -> GateRaceEvent {
        await withTaskGroup(of: GateRaceEvent.self) { group in
            group.addTask {
                await gate.arrival()
                return Task.isCancelled ? .cancelled : .arrived
            }

            group.addTask {
                guard let result = await exitSignal.wait() else {
                    return .cancelled
                }

                return .exited(result)
            }

            while let event = await group.next() {
                if case .cancelled = event {
                    continue
                }

                group.cancelAll()
                return event
            }

            return .cancelled
        }
    }

    /// 拷贝真实发布脚本、合成脚本、打包脚本与多版本更新说明夹具到隔离工作区。
    private static func populateWorkspace(at workRoot: URL) throws {
        let releaseDir = workRoot.appending(path: "scripts/release", directoryHint: .isDirectory)
        let bundleDir = workRoot.appending(path: "scripts/bundle", directoryHint: .isDirectory)

        try FileManager.default.createDirectory(at: releaseDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: bundleDir, withIntermediateDirectories: true)

        for fileName in ["appcast.sh", "compose-appcast.swift"] {
            try FileManager.default.copyItem(
                at: ReleaseFixture.package.appending(path: "scripts/release/\(fileName)"),
                to: releaseDir.appending(path: fileName)
            )
        }

        try FileManager.default.copyItem(
            at: ReleaseFixture.package.appending(path: "scripts/bundle/bundle.sh"),
            to: bundleDir.appending(path: "bundle.sh")
        )

        for version in ["1.8.0", "1.8.0-beta.1"] {
            let notesDir = workRoot.appending(path: "docs/release-notes/\(version)", directoryHint: .isDirectory)
            try FileManager.default.createDirectory(
                at: notesDir.deletingLastPathComponent(),
                withIntermediateDirectories: true
            )
            try FileManager.default.copyItem(
                at: ReleaseFixture.fixtures.appending(path: "release-notes"),
                to: notesDir
            )
        }
    }

    /// 使用系统 `clang` 编译极简 `arm64` 与 `x86_64` 单架构 Mach-O 可执行文件。
    private static func compileStubBinaries(in root: URL) async throws -> [String: URL] {
        let binDir = root.appending(path: "stub-binaries", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: binDir, withIntermediateDirectories: true)

        let source = binDir.appending(path: "main.c")
        try Data("int main(void) { return 0; }\n".utf8).write(to: source)

        var result: [String: URL] = [:]

        for arch in ["arm64", "x86_64"] {
            let output = binDir.appending(path: "Spooky-\(arch)")
            let compile = try await ReleaseFixture.run(
                "/usr/bin/clang",
                ["-arch", arch, "-o", output.path, source.path],
                in: binDir
            )

            guard compile.status == 0 else {
                throw FixtureError(message: "编译 \(arch) 桩可执行文件失败：\(compile.error)")
            }

            result[arch] = output
        }

        return result
    }

    /// 安装 `generate_appcast` 与 `sign_update` 可执行桩脚本。
    private static func installSparkleStubs(into toolsDir: URL) throws {
        let stubs = [
            ("generate_appcast", generateAppcastStubScript),
            ("sign_update", signUpdateStubScript),
        ]

        for (name, body) in stubs {
            let url = toolsDir.appending(path: name)
            try Data(body.utf8).write(to: url)
            try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
        }
    }
}
