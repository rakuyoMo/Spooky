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

    /// 默认基线（`version = "1.1.0"`、`build = "7"`）的裸仓库与工作区 `.git` 缓存任务。
    private static let defaultTemplateTask = Mutex<Task<TemplateSnapshot, any Error>?>(nil)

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

        // 1. 发布脚本与 Info.plist
        try Self.copyScripts(to: workTree)
        try writeInfoPlist(version: version, build: build)

        guard repository else {
            return
        }

        // 2. 默认基线复用进程级模板并重写 origin 路径；其余版本现场执行完整 Git 初始化。
        if version == "1.1.0", build == "7" {
            let template = try await Self.defaultTemplate()
            try Self.writeEntries(template.originEntries, to: origin)
            try Self.writeEntries(
                template.workGitEntries,
                to: workTree.appending(path: ".git"),
                configOriginReplacement: (from: template.originPath, to: origin.path)
            )
        } else {
            try await Self.initializeGitRepository(root: root, workTree: workTree, origin: origin)
        }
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

    /// 运行一条必须成功的命令，返回标准输出。
    @discardableResult
    private static func expectSuccess(
        _ executable: String,
        _ arguments: [String],
        in directory: URL
    ) async throws -> String {
        let result = try await Self.run(executable, arguments, in: directory)

        guard result.status == 0 else {
            throw FixtureError(message: "\(arguments.joined(separator: " ")) 失败：\(result.error)")
        }

        return result.output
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
        try Self.writeInfoPlist(in: workTree, version: version, build: build)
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
        try await Self.expectSuccess("/usr/bin/git", arguments, in: workTree)
    }
}

// MARK: - Template

extension ReleaseFixture {
    /// 模板目录中的单个子目录或文件条目。
    private struct TemplateEntry: Sendable {
        /// 相对模板根目录的路径。
        let path: String

        /// 文件字节内容；为 `nil` 时表示子目录。
        let contents: Data?
    }

    /// 默认基线（`1.1.0` / `7`）已初始化并推送完毕的仓库模板快照。
    private struct TemplateSnapshot: Sendable {
        /// 模板裸仓库路径，写入新测试目录时用于在 `.git/config` 中替换为目标 `origin` 路径。
        let originPath: String

        /// 裸仓库目录内的全部条目。
        let originEntries: [TemplateEntry]

        /// 工作区 `.git` 目录内的全部条目。
        let workGitEntries: [TemplateEntry]
    }

    /// 拷贝发布脚本到工作区的 `scripts/release/`。
    private static func copyScripts(to workTree: URL) throws {
        let scripts = workTree.appending(path: "scripts/release")
        try FileManager.default.createDirectory(at: scripts, withIntermediateDirectories: true)

        for script in ["check-release.sh", "release.sh"] {
            try FileManager.default.copyItem(
                at: Self.package.appending(path: "scripts/release/\(script)"),
                to: scripts.appending(path: script)
            )
        }
    }

    /// 在指定工作区写入 `Sources/Spooky/Info.plist`。
    private static func writeInfoPlist(in workTree: URL, version: String, build: String) throws {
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

    /// 初始化裸仓库与工作区，完成初始提交并推送到 `origin/main`。
    private static func initializeGitRepository(
        root: URL,
        workTree: URL,
        origin: URL
    ) async throws {
        try await expectSuccess(
            "/usr/bin/git",
            ["-c", "init.templateDir=", "init", "-q", "--bare", "-b", "main", origin.path],
            in: root
        )
        try await expectSuccess(
            "/usr/bin/git",
            ["-c", "init.templateDir=", "init", "-q", "-b", "main"],
            in: workTree
        )
        try await expectSuccess("/usr/bin/git", ["config", "user.name", "Spooky Test"], in: workTree)
        try await expectSuccess("/usr/bin/git", ["config", "user.email", "spooky@example.invalid"], in: workTree)
        try await expectSuccess("/usr/bin/git", ["config", "commit.gpgSign", "false"], in: workTree)
        try await expectSuccess("/usr/bin/git", ["remote", "add", "origin", origin.path], in: workTree)
        try await expectSuccess("/usr/bin/git", ["add", "--all"], in: workTree)
        try await expectSuccess("/usr/bin/git", ["commit", "-q", "-m", "初始提交"], in: workTree)
        try await expectSuccess("/usr/bin/git", ["push", "-q", "origin", "main"], in: workTree)
    }

    /// 获取或构建默认基线（`1.1.0` / `7`）仓库模板快照。
    private static func defaultTemplate() async throws -> TemplateSnapshot {
        let task = defaultTemplateTask.withLock { cached in
            if let existing = cached {
                return existing
            }

            let created = Task { try await buildDefaultTemplate() }
            cached = created
            return created
        }

        return try await task.value
    }

    /// 在临时目录构建默认基线仓库，收集裸仓库与工作区 `.git` 条目后清理临时目录。
    private static func buildDefaultTemplate() async throws -> TemplateSnapshot {
        let templateRoot = FileManager.default.temporaryDirectory
            .appending(path: "spooky-release-template-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: templateRoot, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: templateRoot) }

        let templateWork = templateRoot.appending(path: "work")
        let templateOrigin = templateRoot.appending(path: "origin.git")

        try copyScripts(to: templateWork)
        try writeInfoPlist(in: templateWork, version: "1.1.0", build: "7")
        try await initializeGitRepository(root: templateRoot, workTree: templateWork, origin: templateOrigin)

        let originEntries = try collectEntries(under: templateOrigin)
        let workGitEntries = try collectEntries(under: templateWork.appending(path: ".git"))

        return TemplateSnapshot(
            originPath: templateOrigin.path,
            originEntries: originEntries,
            workGitEntries: workGitEntries
        )
    }

    /// 递归读取目录下的子目录与文件字节内容（路径排序后目录先于文件）。
    private static func collectEntries(under root: URL) throws -> [TemplateEntry] {
        let paths = try FileManager.default.subpathsOfDirectory(atPath: root.path).sorted()

        return try paths.map { path in
            let url = root.appending(path: path)
            let isDirectory = try url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory ?? false

            return TemplateEntry(path: path, contents: isDirectory ? nil : try Data(contentsOf: url))
        }
    }

    /// 将模板条目写入目标目录；传入 `configOriginReplacement` 时同步替换根 `config` 中的 `origin` 路径。
    private static func writeEntries(
        _ entries: [TemplateEntry],
        to targetRoot: URL,
        configOriginReplacement: (from: String, to: String)? = nil
    ) throws {
        try FileManager.default.createDirectory(at: targetRoot, withIntermediateDirectories: true)

        for entry in entries {
            let targetURL = targetRoot.appending(path: entry.path)

            guard let contents = entry.contents else {
                try FileManager.default.createDirectory(at: targetURL, withIntermediateDirectories: true)
                continue
            }

            if entry.path == "config", let replacement = configOriginReplacement {
                let text = String(decoding: contents, as: UTF8.self)
                let updated = text.replacingOccurrences(of: replacement.from, with: replacement.to)
                try Data(updated.utf8).write(to: targetURL)
            } else {
                try contents.write(to: targetURL)
            }
        }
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
