import Darwin
import Foundation
import Synchronization

// MARK: - SigtermRunOutcome

/// 向运行中的 `appcast.sh` 发送 `SIGTERM` 后的确定性观测结果。
struct SigtermRunOutcome: Sendable {
    /// 脚本退出码；若被未捕获信号直接终止则为 `-1`。
    let status: Int32

    /// 标准错误输出。
    let error: String

    /// 脚本运行期间创建的暂存目录路径（若未能观测则为 `nil`）。
    let stagingDirectoryPath: String?

    /// 脚本退出后该暂存目录是否仍然残留在磁盘上。
    let stagingStillExists: Bool
}

// MARK: - AppcastStubEnv

/// 隔离 `scripts/release/appcast.sh` 与 `scripts/bundle/bundle.sh` 测试现场：含真实单架构 Mach-O 假 App 与桩 Sparkle 工具。
struct AppcastStubEnv {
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

    /// 运行真实 `scripts/release/appcast.sh`，在进入 `sign_update` 桩后确定性发送 `SIGTERM` 并回收管道。
    func runAppcastWithSigtermDuringSignUpdate(_ arguments: [String]) async throws -> SigtermRunOutcome {
        let syncDir = root.appending(
            path: "sigterm-sync-\(UUID().uuidString)",
            directoryHint: .isDirectory
        )
        try FileManager.default.createDirectory(at: syncDir, withIntermediateDirectories: true)

        let readyFifo = syncDir.appending(path: "ready.fifo")
        let releaseFifo = syncDir.appending(path: "release.fifo")
        let stagingRecord = syncDir.appending(path: "staging-dir.txt")

        guard mkfifo(readyFifo.path, 0o600) == 0, mkfifo(releaseFifo.path, 0o600) == 0 else {
            throw FixtureError(message: "创建同步 FIFO 失败")
        }

        let script = workRoot.appending(path: "scripts/release/appcast.sh").path

        var environment = ProcessInfo.processInfo.environment
        environment["GIT_CONFIG_GLOBAL"] = "/dev/null"
        environment["GIT_CONFIG_SYSTEM"] = "/dev/null"
        environment["GIT_CONFIG_NOSYSTEM"] = "1"
        environment["SPARKLE_PRIVATE_KEY"] = "stub-ed25519-key"
        environment["SPOOKY_SPARKLE_TOOLS"] = sparkleToolsDir.path
        environment["STUB_LOG"] = logFile.path
        environment["STUB_SIGN_UPDATE_HOLD_READY_FIFO"] = readyFifo.path
        environment["STUB_SIGN_UPDATE_HOLD_RELEASE_FIFO"] = releaseFifo.path
        environment["STUB_SIGN_UPDATE_STAGING_RECORD"] = stagingRecord.path

        let syncFiles = SigtermSyncFiles(
            readyFifo: readyFifo,
            releaseFifo: releaseFifo,
            stagingRecord: stagingRecord
        )
        let resolvedEnvironment = environment
        let workDir = workRoot

        return try await Task.detached {
            try Self.executeAppcastAndSendSigterm(
                script: script,
                arguments: arguments,
                workDirectory: workDir,
                environment: resolvedEnvironment,
                syncFiles: syncFiles
            )
        }.value
    }

    /// 在隔离工作区运行真实 `scripts/bundle/bundle.sh`（用于参数校验负向用例）。
    func runBundle(_ arguments: [String]) async throws -> CommandResult {
        let script = workRoot.appending(path: "scripts/bundle/bundle.sh").path

        return try await ReleaseFixture.run("/bin/bash", [script] + arguments, in: workRoot)
    }
}

// MARK: - AppcastStubEnv Fixtures

extension AppcastStubEnv {
    /// `SIGTERM` 确定性同步使用的 FIFO 与暂存目录记录路径。
    private struct SigtermSyncFiles: Sendable {
        /// 桩脚本报到就绪 FIFO。
        let readyFifo: URL

        /// 放行桩脚本继续退出的 FIFO。
        let releaseFifo: URL

        /// 桩脚本写出当前 `staging_dir` 路径的记录文件。
        let stagingRecord: URL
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

    /// `sign_update` 桩脚本：校验清单存在后附加签名标记，并支持通过环境变量注入失败或 FIFO 中断同步。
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

        if [[ -n "${STUB_SIGN_UPDATE_HOLD_READY_FIFO:-}" && -n "${STUB_SIGN_UPDATE_HOLD_RELEASE_FIFO:-}" ]]; then
            printf 'ready\\n' > "$STUB_SIGN_UPDATE_HOLD_READY_FIFO"
            read _ < "$STUB_SIGN_UPDATE_HOLD_RELEASE_FIFO" || true
        fi

        if [[ "${STUB_SIGN_UPDATE_FAIL:-0}" == "1" ]]; then
            echo "错误：桩 sign_update 注入失败" >&2
            exit 1
        fi

        printf '\\n<!-- signed-by-stub -->\\n' >> "$feed_path"
        """

    /// 启动 `appcast.sh`、经 FIFO 确定性等待 `sign_update` 阶段报到后向脚本发 `SIGTERM`，再放行桩并等待脚本退出。
    private static func executeAppcastAndSendSigterm(
        script: String,
        arguments: [String],
        workDirectory: URL,
        environment: [String: String],
        syncFiles: SigtermSyncFiles
    ) throws -> SigtermRunOutcome {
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

        let stderrBox = Mutex(Data())
        let drainGroup = DispatchGroup()

        drainGroup.enter()
        DispatchQueue.global(qos: .userInitiated).async {
            _ = outPipe.fileHandleForReading.readDataToEndOfFile()
            drainGroup.leave()
        }

        drainGroup.enter()
        DispatchQueue.global(qos: .userInitiated).async {
            let data = errPipe.fileHandleForReading.readDataToEndOfFile()
            stderrBox.withLock { $0 = data }
            drainGroup.leave()
        }

        let exited = DispatchSemaphore(value: 0)
        process.terminationHandler = { _ in exited.signal() }

        try process.run()

        // 确定性等待 `sign_update` 桩报到，确保暂存目录已完整创建且脚本位于落盘之前。
        let readyFD = open(syncFiles.readyFifo.path, O_RDONLY)

        if readyFD >= 0 {
            var buffer = [UInt8](repeating: 0, count: 16)
            _ = read(readyFD, &buffer, buffer.count)
            close(readyFD)
        }

        let stagingPath = (try? String(contentsOf: syncFiles.stagingRecord, encoding: .utf8))?
            .trimmingCharacters(in: .whitespacesAndNewlines)

        // 向 `appcast.sh` 自身发送 SIGTERM，再放行阻塞中的桩进程让 bash 立即响应信号处置。
        kill(process.processIdentifier, SIGTERM)

        let releaseFD = open(syncFiles.releaseFifo.path, O_WRONLY)

        if releaseFD >= 0 {
            let newline: [UInt8] = [0x0A]
            _ = write(releaseFD, newline, 1)
            close(releaseFD)
        }

        exited.wait()
        drainGroup.wait()

        let status: Int32 = process.terminationReason == .exit ? process.terminationStatus : -1
        let stagingStillExists = stagingPath.map { FileManager.default.fileExists(atPath: $0) } ?? false

        if let stagingPath, stagingStillExists {
            try? FileManager.default.removeItem(atPath: stagingPath)
        }

        return SigtermRunOutcome(
            status: status,
            error: String(decoding: stderrBox.withLock { $0 }, as: UTF8.self),
            stagingDirectoryPath: stagingPath,
            stagingStillExists: stagingStillExists
        )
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
