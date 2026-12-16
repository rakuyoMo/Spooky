import Foundation
import Synchronization

// MARK: - CommandResult

/// 一次命令的退出码、标准输出与标准错误。
struct CommandResult {
    /// 退出码；被信号结束时为 -1。
    let status: Int32

    /// 标准输出。
    let output: String

    /// 标准错误。
    let error: String
}

// MARK: - ReleaseFixture

/// 发布脚本的测试现场：临时目录里的工作区，建成 Git 仓库时另有作为 origin 的裸仓库。
///
/// 工作区里放着仓库的发布脚本与一份 Info.plist，脚本按自身位置把工作区当作仓库根目录；
/// Git 忽略系统与用户的配置，提交身份只写进工作区的本地配置。
struct ReleaseFixture {
    /// 包所在的仓库根目录。
    static let package = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()
        .deletingLastPathComponent()
        .deletingLastPathComponent()

    /// 测试夹具目录。
    static let fixtures = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()
        .appending(path: "Fixtures")

    /// 本次测试独占的临时目录。
    let root: URL

    /// 工作区。
    var workTree: URL { root.appending(path: "work") }

    /// 作为 origin 的裸仓库；只在建成 Git 仓库时存在。
    var origin: URL { root.appending(path: "origin.git") }

    /// 建好工作区：放好发布脚本，Info.plist 写入给定的版本号与构建号。
    ///
    /// - Parameter repository: 为 true 时再建成 Git 仓库，连同发布脚本提交到 main 并推送到 origin；
    ///   脚本在执行第一条 Git 命令之前就退出的检查传 false，只用到这些文件。
    init(version: String = "1.1.0", build: String = "7", repository: Bool = true) async throws {
        root = FileManager.default.temporaryDirectory.appending(path: "spooky-release-\(UUID().uuidString)")

        let scripts = workTree.appending(path: "scripts/release")
        try FileManager.default.createDirectory(at: scripts, withIntermediateDirectories: true)

        // 1. 发布脚本与 Info.plist
        for script in ["check-release.sh", "release.sh"] {
            try FileManager.default.copyItem(
                at: Self.package.appending(path: "scripts/release/\(script)"),
                to: scripts.appending(path: script)
            )
        }

        try writeInfoPlist(version: version, build: build)

        guard repository else {
            return
        }

        // 2. 裸仓库与工作区，初始分支都是 main
        try await expectSuccess("/usr/bin/git", ["init", "-q", "--bare", "-b", "main", origin.path], in: root)
        try await git("init", "-q", "-b", "main")
        try await git("config", "user.name", "Spooky Test")
        try await git("config", "user.email", "spooky@example.invalid")
        try await git("config", "commit.gpgSign", "false")
        try await git("remote", "add", "origin", origin.path)

        // 3. 提交并推送，origin/main 与本地 main 一致
        try await git("add", "--all")
        try await git("commit", "-q", "-m", "初始提交")
        try await git("push", "-q", "origin", "main")
    }

    /// 在给定目录运行一个程序：Git 不读系统与用户的配置，额外的环境变量覆盖继承的值。
    static func run(
        _ executable: String,
        _ arguments: [String],
        in directory: URL,
        environment: [String: String] = [:]
    ) async throws -> CommandResult {
        var processEnvironment = ProcessInfo.processInfo.environment
        processEnvironment["GIT_CONFIG_GLOBAL"] = "/dev/null"
        processEnvironment["GIT_CONFIG_SYSTEM"] = "/dev/null"
        processEnvironment["GIT_CONFIG_NOSYSTEM"] = "1"
        processEnvironment["GIT_CONFIG_PARAMETERS"] = nil
        processEnvironment["GIT_CONFIG_COUNT"] = nil

        for (key, value) in environment {
            processEnvironment[key] = value
        }

        let resolvedEnvironment = processEnvironment

        return try await Task.detached {
            try Self.executeProcess(
                executable: executable,
                arguments: arguments,
                directory: directory,
                environment: resolvedEnvironment
            )
        }.value
    }

    /// 使用 `Foundation.Process` 启动子进程并并发排空 stdout/stderr 双管道。
    private static func executeProcess(
        executable: String,
        arguments: [String],
        directory: URL,
        environment: [String: String]
    ) throws -> CommandResult {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = arguments
        process.currentDirectoryURL = directory
        process.environment = environment
        process.standardInput = FileHandle.nullDevice

        let stdoutPipe = Pipe()
        let stderrPipe = Pipe()
        process.standardOutput = stdoutPipe
        process.standardError = stderrPipe

        try process.run()

        let stdoutHandle = stdoutPipe.fileHandleForReading
        let stderrHandle = stderrPipe.fileHandleForReading
        let stdoutData = Mutex(Data())
        let stderrData = Mutex(Data())
        let group = DispatchGroup()

        // 并发读取两条输出管道，防止任一缓冲区写满导致子进程死锁。
        group.enter()
        DispatchQueue.global(qos: .userInitiated).async {
            let data = stdoutHandle.readDataToEndOfFile()
            stdoutData.withLock { $0 = data }
            group.leave()
        }

        group.enter()
        DispatchQueue.global(qos: .userInitiated).async {
            let data = stderrHandle.readDataToEndOfFile()
            stderrData.withLock { $0 = data }
            group.leave()
        }

        process.waitUntilExit()
        group.wait()

        let status: Int32 =
            process.terminationReason == .exit ? process.terminationStatus : -1

        return CommandResult(
            status: status,
            output: String(decoding: stdoutData.withLock { $0 }, as: UTF8.self),
            error: String(decoding: stderrData.withLock { $0 }, as: UTF8.self)
        )
    }

    /// 删除本测试创建的临时目录。
    func remove() {
        try? FileManager.default.removeItem(at: root)
    }

    /// 把夹具里的更新说明拷到 `docs/release-notes/<版本号>/`。
    func copyReleaseNotes(version: String) throws {
        let directory = notesDirectory(version: version)
        try FileManager.default.createDirectory(at: directory.deletingLastPathComponent(), withIntermediateDirectories: true)
        try FileManager.default.copyItem(at: Self.fixtures.appending(path: "release-notes"), to: directory)
    }

    /// 某个版本的更新说明目录。
    func notesDirectory(version: String) -> URL {
        workTree.appending(path: "docs/release-notes/\(version)")
    }

    /// 改写工作区里的 Info.plist。
    func writeInfoPlist(version: String, build: String) throws {
        let plist: [String: Any] = [
            "CFBundleIdentifier": "com.rakuyo.spooky",
            "CFBundleShortVersionString": version,
            "CFBundleVersion": build,
        ]

        let directory = workTree.appending(path: "Sources/Spooky")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)

        let data = try PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
        try data.write(to: directory.appending(path: "Info.plist"))
    }

    /// 读出工作区里 Info.plist 的一个键。
    func infoPlistValue(_ key: String) throws -> String? {
        let data = try Data(contentsOf: workTree.appending(path: "Sources/Spooky/Info.plist"))
        let plist = try PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any]
        return plist?[key] as? String
    }

    /// 在工作区运行一个发布脚本。
    func script(_ name: String, _ arguments: String..., environment: [String: String] = [:]) async throws -> CommandResult {
        try await Self.run(
            workTree.appending(path: "scripts/release/\(name)").path,
            arguments,
            in: workTree,
            environment: environment
        )
    }

    /// 在工作区运行 Git，失败时抛出带标准错误的错误。
    @discardableResult
    func git(_ arguments: String...) async throws -> String {
        try await expectSuccess("/usr/bin/git", arguments, in: workTree)
    }

    /// 运行一条必须成功的命令，返回标准输出。
    @discardableResult
    func expectSuccess(_ executable: String, _ arguments: [String], in directory: URL) async throws -> String {
        let result = try await Self.run(executable, arguments, in: directory)

        guard result.status == 0 else {
            throw FixtureError(message: "\(arguments.joined(separator: " ")) 失败：\(result.error)")
        }

        return result.output
    }
}

// MARK: - FixtureError

/// 准备测试仓库时的命令失败。
struct FixtureError: Error, CustomStringConvertible {
    /// 失败的命令与它的标准错误。
    let message: String

    /// 测试失败时显示的说明。
    var description: String { message }
}
