import CryptoKit
import Foundation
import Testing

// MARK: - SwiftBuildCacheActionTests

/// `.github/actions/swift-build-cache/action.yml` 缓存键范围、FFI 隔离与本地缓存恢复测试。
@Suite("Swift 编译缓存 Action 测试")
struct SwiftBuildCacheActionTests {

    /// 修改 `crates/spooky-ffi` 保存缓存后切回旧基线恢复，前置前缀必须变化且不能误命中新版 `.build/out`。
    @Test("修改 spooky-ffi 隔离前缀且切回基线不误恢复")
    func ffiChangeIsolatesPrefixAndPreventsCrossRestore() async throws {
        let env = try await ActionTestEnv()
        defer { env.cleanup() }

        // 1. 计算基线提交 A 的缓存输出并校验版本前缀与总长度上限
        let baselineCommit = try await env.headRevision()
        let outputA = try await env.runCacheScopeStep()

        #expect(outputA.prefix.hasPrefix("swift-build-v2-"), "前缀未升级到 v2：\(outputA.prefix)")
        #expect(outputA.key.hasPrefix("swift-build-v2-"), "缓存键未升级到 v2：\(outputA.key)")
        #expect(outputA.key.count < 512, "缓存键超过 512 字符上限：\(outputA.key.count)")

        // 2. 在提交 B 修改 crates/spooky-ffi 并保存 `.build/out` 哨兵产物
        try await env.commitChange(
            relativePath: "crates/spooky-ffi/src/lib.rs",
            content: "pub fn abi_version() -> u32 { 2 }\n",
            message: "修改 spooky-ffi 导出接口"
        )
        let outputB = try await env.runCacheScopeStep()

        #expect(outputB.prefix != outputA.prefix, "修改 spooky-ffi 后前缀未变化：\(outputB.prefix)")
        try await env.saveBuildOutput(key: outputB.key, sentinel: "from-ffi-commit-B")

        // 3. 切回未改 FFI 的基线提交 A 并尝试按 prefix_A 恢复，必须 miss 且无污染产物
        try await env.checkout(baselineCommit)
        try env.clearBuildOutput()

        let restore = try await env.restoreBuildOutput(key: outputA.key, prefix: outputA.prefix)
        #expect(restore.status == 0, "\(restore.error)")
        #expect(try env.cacheHitOutput() == "cache-hit=false")
        #expect(!env.hasBuildSentinel(), "提交 B 的 .build/out 被错误恢复到了提交 A")
    }

    /// 修改 `crates/uniffi-bindgen` 或 `mise.toml` 时，`prefix` 必须变化并与基线缓存隔离。
    @Test("修改 uniffi-bindgen 或 mise.toml 隔离缓存前缀")
    func bindgenAndMiseChangesIsolatePrefix() async throws {
        let env = try await ActionTestEnv()
        defer { env.cleanup() }

        // 1. 记录基线提交 A 并保存一份基线构建产物
        let baselineCommit = try await env.headRevision()
        let outputA = try await env.runCacheScopeStep()
        try await env.saveBuildOutput(key: outputA.key, sentinel: "from-baseline-A")

        // 2. 修改 crates/uniffi-bindgen 必须生成新前缀且无法命中基线缓存
        try await env.commitChange(
            relativePath: "crates/uniffi-bindgen/src/main.rs",
            content: "fn main() { println!(\"v2\"); }\n",
            message: "修改 uniffi-bindgen"
        )
        let outputBindgen = try await env.runCacheScopeStep()
        try env.clearBuildOutput()

        let bindgenRestore = try await env.restoreBuildOutput(key: outputBindgen.key, prefix: outputBindgen.prefix)
        #expect(outputBindgen.prefix != outputA.prefix, "修改 uniffi-bindgen 后前缀未变化")
        #expect(bindgenRestore.status == 0, "\(bindgenRestore.error)")
        #expect(!env.hasBuildSentinel(), "修改 uniffi-bindgen 后仍误命中了基线缓存")

        // 3. 切回基线并修改 mise.toml（工具链版本清单），必须生成新前缀且无法命中基线缓存
        try await env.checkout(baselineCommit)
        try await env.commitChange(
            relativePath: "mise.toml",
            content: "[tools]\nrust = \"1.100.2\"\n",
            message: "升级 mise.toml 工具链"
        )
        let outputMise = try await env.runCacheScopeStep()
        try env.clearBuildOutput()

        let miseRestore = try await env.restoreBuildOutput(key: outputMise.key, prefix: outputMise.prefix)
        #expect(outputMise.prefix != outputA.prefix, "修改 mise.toml 后前缀未变化")
        #expect(miseRestore.status == 0, "\(miseRestore.error)")
        #expect(!env.hasBuildSentinel(), "修改 mise.toml 后仍误命中了基线缓存")
    }

    /// 仅修改 `crates/spooky-core` 或 `Sources/` 时，前缀保持不变且仍可经 `--restore-prefix` 复用缓存。
    @Test("仅修改 spooky-core 或 Sources 保持前缀并命中增量缓存")
    func coreAndSourcesChangesKeepPrefixAndHitCache() async throws {
        let env = try await ActionTestEnv()
        defer { env.cleanup() }

        // 1. 在基线提交保存 `.build/out` 哨兵产物
        let outputA = try await env.runCacheScopeStep()
        try await env.saveBuildOutput(key: outputA.key, sentinel: "from-baseline-A")

        // 2. 仅修改 crates/spooky-core：prefix 不变、key 改变，前缀恢复命中
        try await env.commitChange(
            relativePath: "crates/spooky-core/src/lib.rs",
            content: "pub fn core_impl() -> u32 { 2 }\n",
            message: "修改 spooky-core 内部实现"
        )
        let outputCore = try await env.runCacheScopeStep()
        try env.clearBuildOutput()

        let coreRestore = try await env.restoreBuildOutput(key: outputCore.key, prefix: outputCore.prefix)
        #expect(outputCore.prefix == outputA.prefix, "仅改 spooky-core 时前缀不应变化")
        #expect(outputCore.key != outputA.key, "仅改 spooky-core 时精确键应当变化")
        #expect(coreRestore.status == 0, "\(coreRestore.error)")
        #expect(try env.readBuildSentinel() == "from-baseline-A")

        // 3. 仅修改 Sources/App.swift：prefix 不变、key 改变，前缀恢复命中
        try await env.commitChange(
            relativePath: "Sources/App.swift",
            content: "let appVersion = 2\n",
            message: "修改 Swift 源码"
        )
        let outputSwift = try await env.runCacheScopeStep()
        try env.clearBuildOutput()

        let swiftRestore = try await env.restoreBuildOutput(key: outputSwift.key, prefix: outputSwift.prefix)
        #expect(outputSwift.prefix == outputA.prefix, "仅改 Sources 时前缀不应变化")
        #expect(outputSwift.key != outputCore.key, "仅改 Sources 时精确键应当变化")
        #expect(swiftRestore.status == 0, "\(swiftRestore.error)")
        #expect(try env.readBuildSentinel() == "from-baseline-A")
    }
}

// MARK: - ActionTestEnv

/// 解析并执行 `.github/actions/swift-build-cache/action.yml` 与 `scripts/ci/local-cache.sh` 的隔离测试环境。
private struct ActionTestEnv {
    /// 缓存范围步骤输出的关键字段。
    struct ScopeOutput {
        /// 恢复前缀（`steps.cache.outputs.prefix`）。
        let prefix: String

        /// 精确缓存键（`steps.cache.outputs.key`）。
        let key: String
    }

    /// 真实 `swift-build-cache` composite action 路径。
    private static let actionURL = ReleaseFixture.package
        .appending(path: ".github/actions/swift-build-cache/action.yml")

    /// 真实宿主机本地缓存脚本路径。
    private static let localCacheScriptPath = ReleaseFixture.package
        .appending(path: "scripts/ci/local-cache.sh")
        .path

    /// 测试独占临时根目录。
    let root: URL

    /// 临时 Git 仓库目录。
    let repoDir: URL

    /// 桩工具目录（含 `xcodebuild` 与 `xcrun`）。
    let stubBinDir: URL

    /// 本地缓存目录。
    let cacheRoot: URL

    /// 本地缓存锁与临时目录。
    let tmpDir: URL

    /// 模拟 `GITHUB_OUTPUT` 文件路径。
    let githubOutput: URL

    /// 模拟 `GITHUB_ENV` 文件路径。
    let githubEnv: URL

    /// 解析自 `action.yml` 的 `PACKAGE_INPUTS` `hashFiles(...)` 文件路径列表。
    let packageInputPaths: [String]

    /// 解析自 `action.yml` 的 `确定构建缓存范围` 步骤 `run:` 脚本正文。
    let scopeScript: String

    /// 创建包含完整目录结构、初始提交与桩工具的临时 Git 仓库；初始化任一步失败时自动清理临时目录。
    init() async throws {
        // 1. 解析真实的 swift-build-cache/action.yml 并核对恢复步骤均引用 steps.cache.outputs.prefix
        let actionText = try String(contentsOf: Self.actionURL, encoding: .utf8)
        #expect(actionText.contains("--restore-prefix \"${{ steps.cache.outputs.prefix }}-\""))
        #expect(actionText.contains("restore-keys: ${{ steps.cache.outputs.prefix }}-"))
        packageInputPaths = try Self.parsePackageInputPaths(in: actionText)
        scopeScript = try Self.parseCacheScopeRunScript(in: actionText)

        // 2. 初始化临时目录树路径，在全部存储属性就绪后统一保护落盘与 Git 初始化，失败时自动清理
        root = FileManager.default.temporaryDirectory
            .appending(path: "spooky-swift-cache-action-\(UUID().uuidString)", directoryHint: .isDirectory)
        repoDir = root.appending(path: "repo", directoryHint: .isDirectory)
        stubBinDir = root.appending(path: "bin", directoryHint: .isDirectory)
        cacheRoot = root.appending(path: "mount/spooky-ci", directoryHint: .isDirectory)
        tmpDir = root.appending(path: "tmp", directoryHint: .isDirectory)
        githubOutput = root.appending(path: "github_output.txt")
        githubEnv = root.appending(path: "github_env.txt")

        do {
            for dir in [repoDir, stubBinDir, cacheRoot.deletingLastPathComponent(), tmpDir] {
                try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            }

            try Data().write(to: githubOutput)
            try Data().write(to: githubEnv)

            // 3. 安装固定输出的 xcodebuild 与 xcrun 桩脚本，确保不同机器环境结果确定
            try Self.installStub(
                named: "xcodebuild",
                body: "printf 'Xcode 16.4\\nBuild version 16F6\\n'",
                in: stubBinDir
            )
            try Self.installStub(
                named: "xcrun",
                body: "printf '24F74\\n'",
                in: stubBinDir
            )

            // 4. 写入模拟仓库的全部基础文件
            let initialFiles: [String: String] = [
                "Package.swift": "// swift-tools-version: 6.2\n",
                "Package.resolved": "{}\n",
                "Sources/Spooky/Info.plist": "<plist version=\"1.0\"><dict/></plist>\n",
                "Sources/App.swift": "let appVersion = 1\n",
                "Tests/AppTests.swift": "let testVersion = 1\n",
                "mise.toml": "[tools]\nrust = \"1.100.1\"\n",
                "Cargo.toml": "[workspace]\nmembers = [\"crates/*\"]\n",
                "Cargo.lock": "version = 4\n",
                "scripts/rust/build-rust.sh": "#!/bin/bash\nexit 0\n",
                "scripts/bundle/slim-bundle.swift": "print(\"ok\")\n",
                "scripts/bundle/run-slim-bundle.sh": "#!/bin/bash\nexit 0\n",
                "crates/spooky-ffi/src/lib.rs": "pub fn abi_version() -> u32 { 1 }\n",
                "crates/uniffi-bindgen/src/main.rs": "fn main() { println!(\"v1\"); }\n",
                "crates/spooky-core/src/lib.rs": "pub fn core_impl() -> u32 { 1 }\n",
            ]

            for (relativePath, content) in initialFiles {
                try Self.writeFile(relativePath, content: content, under: repoDir)
            }

            // 5. 复用 ReleaseFixture.run 初始化隔离配置的 Git 仓库并生成基线提交
            try await runGit(["-c", "init.templateDir=", "init", "-q", "-b", "main"])
            try await runGit(["config", "user.name", "Spooky Test"])
            try await runGit(["config", "user.email", "spooky@example.invalid"])
            try await runGit(["config", "commit.gpgSign", "false"])
            try await runGit(["add", "--all"])
            try await runGit(["commit", "-q", "-m", "基线提交"])
        } catch {
            cleanup()
            throw error
        }
    }

    /// 清理测试临时目录。
    func cleanup() {
        try? FileManager.default.removeItem(at: root)
    }

    /// 读取当前 `HEAD` 提交哈希。
    func headRevision() async throws -> String {
        let result = try await ReleaseFixture.run("/usr/bin/git", ["rev-parse", "HEAD"], in: repoDir)
        #expect(result.status == 0, "\(result.error)")
        return result.output.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// 修改指定路径文件并提交到临时 Git 仓库。
    func commitChange(relativePath: String, content: String, message: String) async throws {
        try Self.writeFile(relativePath, content: content, under: repoDir)

        let addResult = try await ReleaseFixture.run("/usr/bin/git", ["add", relativePath], in: repoDir)
        #expect(addResult.status == 0, "\(addResult.error)")

        let commitResult = try await ReleaseFixture.run("/usr/bin/git", ["commit", "-q", "-m", message], in: repoDir)
        #expect(commitResult.status == 0, "\(commitResult.error)")
    }

    /// 切换到指定提交或分支。
    func checkout(_ revision: String) async throws {
        let result = try await ReleaseFixture.run("/usr/bin/git", ["checkout", "-q", revision], in: repoDir)
        #expect(result.status == 0, "\(result.error)")
    }

    /// 按 `action.yml` 的 `PACKAGE_INPUTS` 与 `run:` 真实执行缓存范围计算步骤。
    func runCacheScopeStep() async throws -> ScopeOutput {
        try Data().write(to: githubOutput)
        try Data().write(to: githubEnv)

        let packageInputsHash = try computeHashFiles(packageInputPaths)
        let basePath = ProcessInfo.processInfo.environment["PATH"] ?? "/usr/bin:/bin"

        let result = try await ReleaseFixture.run(
            "/bin/bash",
            ["-euo", "pipefail", "-c", scopeScript],
            in: repoDir,
            environment: [
                "PATH": stubBinDir.path + ":" + basePath,
                "RUNNER_OS": "macOS",
                "RUNNER_ARCH": "ARM64",
                "GITHUB_JOB": "test",
                "PACKAGE_INPUTS": packageInputsHash,
                "GITHUB_OUTPUT": githubOutput.path,
                "GITHUB_ENV": githubEnv.path,
            ]
        )

        #expect(result.status == 0, "执行 action.yml 缓存范围脚本失败：\(result.error)")

        let outputs = try parseKeyValueFile(githubOutput)
        let prefix = try #require(outputs["prefix"], "缺少 prefix 输出")
        let key = try #require(outputs["key"], "缺少 key 输出")

        return ScopeOutput(prefix: prefix, key: key)
    }

    /// 写入 `.build/out/sentinel.txt` 并经真实 `scripts/ci/local-cache.sh save` 归档保存。
    func saveBuildOutput(key: String, sentinel: String) async throws {
        try Self.writeFile(".build/out/sentinel.txt", content: sentinel, under: repoDir)

        let result = try await ReleaseFixture.run(
            "/bin/bash",
            [
                Self.localCacheScriptPath,
                "save",
                "--bucket",
                "swift-build-test",
                "--key",
                key,
                "--base",
                repoDir.path,
                ".build/out",
            ],
            in: root,
            environment: localCacheEnv()
        )
        #expect(result.status == 0, "local-cache save 失败：\(result.error)")
    }

    /// 经真实 `scripts/ci/local-cache.sh restore` 尝试恢复 `.build/out`。
    func restoreBuildOutput(key: String, prefix: String) async throws -> CommandResult {
        try Data().write(to: githubOutput)

        return try await ReleaseFixture.run(
            "/bin/bash",
            [
                Self.localCacheScriptPath,
                "restore",
                "--bucket",
                "swift-build-test",
                "--key",
                key,
                "--restore-prefix",
                "\(prefix)-",
                "--base",
                repoDir.path,
                "--output-key",
                "cache-hit",
            ],
            in: root,
            environment: localCacheEnv()
        )
    }

    /// 清空工作区内的 `.build` 目录，模拟全新的构建检出。
    func clearBuildOutput() throws {
        let buildDir = repoDir.appending(path: ".build")

        if FileManager.default.fileExists(atPath: buildDir.path) {
            try FileManager.default.removeItem(at: buildDir)
        }
    }

    /// 判断 `.build/out/sentinel.txt` 是否存在。
    func hasBuildSentinel() -> Bool {
        FileManager.default.fileExists(atPath: repoDir.appending(path: ".build/out/sentinel.txt").path)
    }

    /// 读取 `.build/out/sentinel.txt` 内容。
    func readBuildSentinel() throws -> String {
        try String(contentsOf: repoDir.appending(path: ".build/out/sentinel.txt"), encoding: .utf8)
    }

    /// 读取最后一行 `GITHUB_OUTPUT` 缓存命中标记。
    func cacheHitOutput() throws -> String {
        let text = try String(contentsOf: githubOutput, encoding: .utf8)
            .trimmingCharacters(in: .whitespacesAndNewlines)

        return text.split(separator: "\n").last.map(String.init) ?? ""
    }
}

// MARK: - Private Helpers

extension ActionTestEnv {
    /// 从 `action.yml` 提取 `PACKAGE_INPUTS: ${{ hashFiles(...) }}` 中的文件路径列表（跳过 `#` 注释行）。
    private static func parsePackageInputPaths(in actionText: String) throws -> [String] {
        guard
            let line = actionText
                .split(separator: "\n")
                .first(where: { rawLine in
                    let trimmed = rawLine.trimmingCharacters(in: .whitespaces)
                    return !trimmed.hasPrefix("#")
                        && trimmed.contains("PACKAGE_INPUTS:")
                        && trimmed.contains("hashFiles(")
                })
        else {
            throw FixtureError(message: "未在 action.yml 中找到 PACKAGE_INPUTS hashFiles(...) 定义")
        }

        // 提取 hashFiles(...) 括号中全部单引号包裹的文件路径
        guard
            let start = line.range(of: "hashFiles(")?.upperBound,
            let end = line[start...].firstIndex(of: ")")
        else {
            throw FixtureError(message: "无法解析 PACKAGE_INPUTS hashFiles(...) 参数列表")
        }

        let inner = String(line[start ..< end])
        var paths: [String] = []
        var cursor = inner.startIndex

        while let openQuote = inner[cursor...].firstIndex(of: "'") {
            let contentStart = inner.index(after: openQuote)

            guard let closeQuote = inner[contentStart...].firstIndex(of: "'") else {
                break
            }

            paths.append(String(inner[contentStart ..< closeQuote]))
            cursor = inner.index(after: closeQuote)
        }

        guard !paths.isEmpty else {
            throw FixtureError(message: "PACKAGE_INPUTS hashFiles(...) 路径列表为空")
        }

        return paths
    }

    /// 从 `action.yml` 提取 `id: cache` 步骤的 `run: |` / `|-` / `|+` 块级脚本正文，遇下一个步骤边界即停止。
    private static func parseCacheScopeRunScript(in actionText: String) throws -> String {
        let lines = actionText.components(separatedBy: "\n")

        guard
            let idIndex = lines.firstIndex(where: {
                let trimmed = $0.trimmingCharacters(in: .whitespaces)
                return trimmed == "id: cache" || trimmed == "- id: cache"
            })
        else {
            throw FixtureError(message: "未在 action.yml 中找到 id: cache 步骤")
        }

        // 仅在当前步骤内查找 run 字面量块，遇到下一个 `- name:` 或 `- id:` 步骤边界即停止
        var runIndex: Int?

        for index in (idIndex + 1) ..< lines.count {
            let trimmed = lines[index].trimmingCharacters(in: .whitespaces)

            if trimmed.hasPrefix("#") {
                continue
            }

            if trimmed.hasPrefix("- name:") || trimmed.hasPrefix("- id:") {
                break
            }

            if trimmed == "run: |" || trimmed == "run: |-" || trimmed == "run: |+" {
                runIndex = index
                break
            }
        }

        guard let runIndex else {
            throw FixtureError(message: "未在 id: cache 步骤中找到 run: | / |- / |+ 脚本块")
        }

        let runIndent = lines[runIndex].prefix { $0 == " " }.count
        var bodyLines: [String] = []
        var contentIndent: Int?

        // 按 YAML 字面量块缩进规则收集直到缩进回退到 run: 层级为止
        for line in lines[(runIndex + 1)...] {
            if line.trimmingCharacters(in: .whitespaces).isEmpty {
                bodyLines.append("")
                continue
            }

            let leadingSpaces = line.prefix { $0 == " " }.count

            if leadingSpaces <= runIndent {
                break
            }

            let indent = contentIndent ?? leadingSpaces
            contentIndent = indent

            let dropCount = min(indent, leadingSpaces)
            bodyLines.append(String(line.dropFirst(dropCount)))
        }

        guard !bodyLines.isEmpty else {
            throw FixtureError(message: "id: cache 的 run: | 脚本块为空")
        }

        return bodyLines.joined(separator: "\n")
    }

    /// 写入可执行桩脚本到指定目录。
    private static func installStub(named name: String, body: String, in directory: URL) throws {
        let url = directory.appending(path: name)
        try Data("#!/bin/bash\n\(body)\n".utf8).write(to: url)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
    }

    /// 在指定目录下创建父目录并写入 UTF-8 文本文件。
    private static func writeFile(_ relativePath: String, content: String, under directory: URL) throws {
        let url = directory.appending(path: relativePath)
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data(content.utf8).write(to: url)
    }

    /// 复用 `ReleaseFixture.run` 在临时仓库中执行必须成功的隔离 Git 命令。
    private func runGit(_ arguments: [String]) async throws {
        let result = try await ReleaseFixture.run("/usr/bin/git", arguments, in: repoDir)

        guard result.status == 0 else {
            throw FixtureError(message: "git \(arguments.joined(separator: " ")) 失败：\(result.error)")
        }
    }

    /// 构造运行 `local-cache.sh` 所需的环境变量。
    private func localCacheEnv() -> [String: String] {
        [
            "SPOOKY_LOCAL_CACHE_DIR": cacheRoot.path,
            "TMPDIR": tmpDir.path,
            "GITHUB_OUTPUT": githubOutput.path,
        ]
    }

    /// 模拟 GitHub Actions `hashFiles(...)`：逐个对匹配文件求 SHA-256，再汇总求最终 64 位十六进制 SHA-256。
    private func computeHashFiles(_ relativePaths: [String]) throws -> String {
        var combined = SHA256()

        for path in relativePaths.sorted() {
            let fileURL = repoDir.appending(path: path)

            guard FileManager.default.fileExists(atPath: fileURL.path) else {
                continue
            }

            let data = try Data(contentsOf: fileURL)
            let fileDigest = SHA256.hash(data: data)
            combined.update(data: Data(fileDigest))
        }

        return combined.finalize().map { String(format: "%02x", $0) }.joined()
    }

    /// 解析 `GITHUB_OUTPUT` 键值对文件。
    private func parseKeyValueFile(_ url: URL) throws -> [String: String] {
        let text = try String(contentsOf: url, encoding: .utf8)
        var values: [String: String] = [:]

        for line in text.split(separator: "\n") {
            guard let eq = line.firstIndex(of: "=") else {
                continue
            }

            let key = String(line[..<eq])
            let value = String(line[line.index(after: eq)...])
            values[key] = value
        }

        return values
    }
}
