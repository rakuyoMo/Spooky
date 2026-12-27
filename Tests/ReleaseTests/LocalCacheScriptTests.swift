import Darwin
import Foundation
import Synchronization
import Testing

// MARK: - LocalCacheScriptTests

/// `scripts/ci/local-cache.sh` 的原子事务安装、损坏清理、只读防护、软链接保护与 WAL 崩溃恢复测试。
@Suite("本地缓存脚本测试")
struct LocalCacheScriptTests {

    /// 截断损坏归档自动清理自身与 `.key` 且无目标残留；流校验完好而本地解压失败时保留好归档。
    @Test("损坏归档清理与本地解压失败保留好归档")
    func corruptedArchiveCleanedAndIntactArchivePreserved() async throws {
        let env = try CacheTestEnv()
        defer { env.cleanup() }

        try await env.saveFiles(bucket: "test-bucket", key: "key-intact", files: ["good.txt": "ok"])
        let archive = try #require(
            env
                .findInBucket("test-bucket") {
                    $0.lastPathComponent.hasSuffix(".tar.zst") || $0.lastPathComponent.hasSuffix(".tar")
                }
        )
        let keyFile = try #require(env.findInBucket("test-bucket") { $0.pathExtension == "key" })

        // 1. 本地 tar 解压失败但只读流校验通过时，保留共享桶内的好归档
        let stubBin = try env.installTarStub(
            name: "stub-extract-fail",
            body: "if [[ \"$*\" == *\"-xpf\"* ]]; then exit 1; fi\nexec /usr/bin/tar \"$@\""
        )
        let basePath = ProcessInfo.processInfo.environment["PATH"] ?? "/usr/bin:/bin"
        let localFail = try await env.restore(
            bucket: "test-bucket",
            key: "key-intact",
            environment: ["PATH": stubBin.path + ":" + basePath]
        )
        #expect(localFail.status == 0)
        #expect(try env.outputValue() == "cache-hit=false")
        #expect(FileManager.default.fileExists(atPath: archive.path))
        #expect(FileManager.default.fileExists(atPath: keyFile.path))

        // 2. 截断损坏归档时自动移除归档与 `.key`，且无目标目录残留
        try Data("bad".utf8).write(to: archive)
        let corruptRestore = try await env.restore(bucket: "test-bucket", key: "key-intact")
        #expect(corruptRestore.status == 0)
        #expect(try env.outputValue() == "cache-hit=false")
        #expect(try env.baseEntries().isEmpty)
        #expect(!FileManager.default.fileExists(atPath: archive.path))
        #expect(!FileManager.default.fileExists(atPath: keyFile.path))
    }

    /// 只读子目录导致精确命中安装失败时完整回滚并回退前缀；根基准目录只读时安全未命中且保留归档。
    @Test("只读子目录回滚回退前缀与只读根目录保留归档")
    func readonlySubdirRollbackAndReadonlyBasePreservation() async throws {
        let env = try CacheTestEnv()
        defer { env.cleanup() }

        try await env.saveFiles(bucket: "test-bucket", key: "prefix-v1", files: ["fallback.txt": "from-fallback"])
        try await env.saveFiles(
            bucket: "test-bucket",
            key: "prefix-v2",
            files: ["existing.txt": "new-content", "ro-sub/added.txt": "added"]
        )

        try env.writeFile("existing.txt", content: "original-content", under: env.baseDir)
        try env.writeFile("ro-sub/keep.txt", content: "keep", under: env.baseDir)
        try env.setMode(0o555, "ro-sub")
        defer { try? env.setMode(0o755, "ro-sub") }

        let restore = try await env.restore(bucket: "test-bucket", key: "prefix-v2", prefix: "prefix-")
        #expect(restore.status == 0)
        #expect(try env.outputValue() == "cache-hit=false")
        #expect(try env.readFile("existing.txt") == "original-content")
        #expect(try env.readFile("ro-sub/keep.txt") == "keep")
        #expect(!env.hasEntry("ro-sub/added.txt"))
        #expect(try env.readFile("fallback.txt") == "from-fallback")
        #expect(try env.transactionDirs().isEmpty)

        // 根基准目录设为 0555 时安全未命中，且不删除有效归档
        let roBase = env.root.appending(path: "ro-base", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: roBase, withIntermediateDirectories: true)
        try env.setMode(0o555, at: roBase)
        defer { try? env.setMode(0o755, at: roBase) }

        let roRestore = try await env.restore(bucket: "test-bucket", key: "prefix-v1", into: roBase)
        #expect(roRestore.status == 0)
        #expect(try env.outputValue() == "cache-hit=false")
        #expect(env.findInBucket("test-bucket") { $0.pathExtension == "key" } != nil)
    }

    /// 替换目标软链接失败回滚后原软链接恢复、外部文件权限不被篡改；悬空软链接可正常 `save` 与 `restore`。
    @Test("软链接替换失败回滚保护与悬空软链接往返")
    func symlinkProtectionAndDanglingSymlinkRoundTrip() async throws {
        let env = try CacheTestEnv()
        defer { env.cleanup() }

        let outsideFile = env.root.appending(path: "outside.txt")
        try Data("outside".utf8).write(to: outsideFile)
        try env.setMode(0o444, at: outsideFile)
        try await env.saveFiles(
            bucket: "sym-bucket",
            key: "key-sym-fail",
            files: ["00_link/inner.txt": "inner", "zz_ro/added.txt": "added"]
        )

        let targetLink = env.baseDir.appending(path: "00_link")
        try FileManager.default.createSymbolicLink(atPath: targetLink.path, withDestinationPath: outsideFile.path)
        let hookDir = try env.installRenameHook()
        let restoreSym = try await env.assertRollbackWithReadonlyTrigger(
            bucket: "sym-bucket",
            key: "key-sym-fail",
            hookDir: hookDir
        )
        #expect(restoreSym.status == 0)
        #expect(try env.outputValue() == "cache-hit=false")
        #expect(try FileManager.default.destinationOfSymbolicLink(atPath: targetLink.path) == outsideFile.path)
        #expect(try String(contentsOf: outsideFile, encoding: .utf8) == "outside")
        #expect(try env.mode(of: outsideFile) == 0o444)

        // 悬空软链接往返保存与恢复
        try await env.saveFiles(bucket: "dangling-bucket", key: "key-dangling", symlinks: ["dangling": "/nonexistent/spooky"])
        let danglingDst = env.root.appending(path: "dst-dangling", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: danglingDst, withIntermediateDirectories: true)

        let restoreDangling = try await env.restore(bucket: "dangling-bucket", key: "key-dangling", into: danglingDst)
        #expect(restoreDangling.status == 0)
        #expect(try env.outputValue() == "cache-hit=true")
        #expect(
            try FileManager.default
                .destinationOfSymbolicLink(atPath: danglingDst.appending(path: "dangling").path) == "/nonexistent/spooky"
        )
    }
}

// MARK: - Readonly & Structure Rollback Tests

extension LocalCacheScriptTests {
    /// 归档内置 `0555` 只读目录可正确跨父目录安装并保留 `0555` 权限；
    /// 安装后续项失败时，`0555` 目录与多级新建目录树均完整回滚且无任何残留。
    @Test("归档内只读目录安装与多级新建目录回滚无残留")
    func readonlyArchiveDirectoryInstallAndHierarchyRollback() async throws {
        let env = try CacheTestEnv()
        defer { env.cleanup() }

        try await env.saveFiles(
            bucket: "ro-arch-bucket",
            key: "ro-arch-only",
            files: ["ro_dir/inner.txt": "ro-data"],
            dirModes: ["ro_dir": 0o555]
        )
        let installDst = env.root.appending(path: "dst-ro-arch", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: installDst, withIntermediateDirectories: true)

        let installResult = try await env.restore(bucket: "ro-arch-bucket", key: "ro-arch-only", into: installDst)
        #expect(installResult.status == 0)
        #expect(try env.outputValue() == "cache-hit=true")
        #expect(try env.readFile("ro_dir/inner.txt", under: installDst) == "ro-data")

        let installedRoDir = installDst.appending(path: "ro_dir")
        #expect(try env.mode(of: installedRoDir) == 0o555)
        try? env.setMode(0o755, at: installedRoDir)

        // 含 `0555` 目录、多级新建目录与失败末项的归档，回滚后目标基准目录无任何残留
        try await env.saveFiles(
            bucket: "ro-arch-bucket",
            key: "ro-arch-fail",
            files: ["00_ro/inner.txt": "ro", "11_tree/sub/deep/leaf.txt": "leaf", "zz_ro/added.txt": "added"],
            dirModes: ["00_ro": 0o555]
        )

        let hookDir = try env.installRenameHook()
        let rbResult = try await env.assertRollbackWithReadonlyTrigger(
            bucket: "ro-arch-bucket",
            key: "ro-arch-fail",
            hookDir: hookDir
        )
        #expect(rbResult.status == 0)
        #expect(try env.outputValue() == "cache-hit=false")
        #expect(!env.hasEntry("00_ro"))
        #expect(!env.hasEntry("11_tree"))
    }

    /// 既有目录替换为软链接、既有软链接替换为目录后遭遇后续失败，回滚完整恢复原目录树与原软链接。
    @Test("既有目录与软链接互相替换失败回滚恢复原状")
    func directoryAndSymlinkMutualReplacementRollback() async throws {
        let env = try CacheTestEnv()
        defer { env.cleanup() }

        let outside = env.root.appending(path: "outside-target.txt")
        try Data("outside".utf8).write(to: outside)

        try await env.saveFiles(
            bucket: "swap-bucket",
            key: "swap-key",
            files: ["01_link_to_dir/new.txt": "new-dir", "zz_ro/added.txt": "added"],
            symlinks: ["00_dir_to_link": outside.path]
        )

        try env.writeFile("00_dir_to_link/old.txt", content: "old-dir", under: env.baseDir)
        try FileManager.default.createSymbolicLink(
            atPath: env.baseDir.appending(path: "01_link_to_dir").path,
            withDestinationPath: outside.path
        )
        let hookDir = try env.installRenameHook()
        let result = try await env.assertRollbackWithReadonlyTrigger(bucket: "swap-bucket", key: "swap-key", hookDir: hookDir)
        #expect(result.status == 0)
        #expect(try env.outputValue() == "cache-hit=false")
        #expect(try env.readFile("00_dir_to_link/old.txt", under: env.baseDir) == "old-dir")
        #expect(
            try FileManager.default
                .destinationOfSymbolicLink(atPath: env.baseDir.appending(path: "01_link_to_dir").path) == outside.path
        )
    }
}

// MARK: - Signal & WAL Recovery Tests

extension LocalCacheScriptTests {
    /// 备份阶段刚完成时发送 `SIGTERM` / `SIGINT`，以及向外层 `local-cache.sh` Bash 父进程真实发送 `SIGTERM`，
    /// 均通过信号转发完整回滚原文件且不走前缀回退。
    @Test("内外层 SIGTERM 与 SIGINT 信号中断精确回滚且不走前缀回退")
    func signalInterruptAndOuterBashSigtermRollBack() async throws {
        let env = try CacheTestEnv()
        defer { env.cleanup() }

        try await env.saveFiles(bucket: "sig-bucket", key: "sig-v1", files: ["fallback.txt": "fallback"])
        try await env.saveFiles(bucket: "sig-bucket", key: "sig-v2", files: ["target.txt": "new-data"])
        let hookDir = try env.installRenameHook()

        // 1. 安装子进程内自发 SIGTERM / SIGINT 验证回滚与退出码
        for (mode, expectedCode) in [("signal_term", Int32(143)), ("signal_int", Int32(130))] {
            try env.writeFile("target.txt", content: "original-data", under: env.baseDir)
            let result = try await env.restore(bucket: "sig-bucket", key: "sig-v2", prefix: "sig-", hook: (hookDir, mode))
            #expect(result.status == expectedCode)
            #expect(try env.readFile("target.txt") == "original-data")
            #expect(!env.hasEntry("fallback.txt"))
            #expect(try env.transactionDirs().isEmpty)
        }

        // 2. 通过命名管道同步，向外层 Bash 父进程真实发送 SIGTERM 验证端到端转发回滚
        try env.writeFile("target.txt", content: "original-data")
        let readyFifo = try env.createFifo(named: "install-ready.fifo")
        let outerTerm = try await env.runCacheWithSigtermOnFifo(
            ["restore", "--bucket", "sig-bucket", "--key", "sig-v2", "--restore-prefix", "sig-", "--base", env.baseDir.path],
            readyFifo: readyFifo,
            environment: [
                "PYTHONPATH": hookDir.path,
                "SPOOKY_TEST_HOOK_MODE": "wait_fifo_signal",
                "SPOOKY_TEST_READY_FIFO": readyFifo.path,
            ]
        )
        #expect(outerTerm.status == 143)
        #expect(try env.readFile("target.txt") == "original-data")
        #expect(!env.hasEntry("fallback.txt"))
        #expect(try env.transactionDirs().isEmpty)
    }

    /// 打包阶段向外层 `local-cache.sh` Bash 父进程发送 `SIGTERM` 时立即终止子管道、清理半截 `.tmp.*` 并以 143 退出。
    @Test("打包阶段外层 SIGTERM 立即清理临时文件并以 143 退出")
    func outerBashSigtermDuringSaveCleansTempFiles() async throws {
        let env = try CacheTestEnv()
        defer { env.cleanup() }

        let readyFifo = try env.createFifo(named: "tar-ready.fifo")
        let stubBin = try env.installTarStub(
            name: "stub-tar-block",
            body: "printf 'ready\\n' > \"\(readyFifo.path)\"\nexec tail -f /dev/null"
        )
        try env.writeFile("payload.txt", content: "data", under: env.baseDir)

        let basePath = ProcessInfo.processInfo.environment["PATH"] ?? "/usr/bin:/bin"
        let result = try await env.runCacheWithSigtermOnFifo(
            ["save", "--bucket", "pack-sig-bucket", "--key", "pack-k1", "--base", env.baseDir.path, "payload.txt"],
            readyFifo: readyFifo,
            environment: ["PATH": stubBin.path + ":" + basePath]
        )
        let leftovers = (
            try? FileManager.default
                .contentsOfDirectory(atPath: env.cacheRoot.appending(path: "pack-sig-bucket").path)
        ) ?? []
        #expect(result.status == 143)
        #expect(!leftovers.contains { $0.hasPrefix(".tmp.") })
    }

    /// 模拟 `SIGKILL` 异常崩溃后，下次 `restore` 与 `save` 均自动重放 WAL 恢复原文件并清理残留事务目录。
    @Test("SIGKILL 崩溃后下次 restore 与 save 自动重放 WAL 恢复")
    func sigkillRecoveryOnNextRestoreAndSave() async throws {
        let env = try CacheTestEnv()
        defer { env.cleanup() }

        try await env.saveFiles(bucket: "kill-bucket", key: "kill-v1", files: ["target.txt": "new-data"])
        let hookDir = try env.installRenameHook()

        // 1. 强杀后由下次 restore 重放 WAL 恢复原文件
        try env.writeFile("target.txt", content: "original-data")
        #expect(try await env.restore(bucket: "kill-bucket", key: "kill-v1", hook: (hookDir, "sigkill")).status == 137)
        #expect(try env.transactionDirs().count == 1)

        #expect(try await env.restore(bucket: "kill-bucket", key: "kill-miss").status == 0)
        #expect(try env.readFile("target.txt") == "original-data")
        #expect(try env.transactionDirs().isEmpty)

        // 2. 强杀后由下次 save 重放 WAL 恢复再打包
        #expect(try await env.restore(bucket: "kill-bucket", key: "kill-v1", hook: (hookDir, "sigkill")).status == 137)
        let nextSave = try await env.runCache([
            "save",
            "--bucket",
            "kill-bucket",
            "--key",
            "kill-recovered",
            "--base",
            env.baseDir.path,
            "target.txt",
        ])
        #expect(nextSave.status == 0)
        #expect(try env.readFile("target.txt") == "original-data")
        #expect(try env.transactionDirs().isEmpty)
    }

    /// 提交后清理 `txn_dir` 遇 `PermissionError` 保持已安装文件完整并返回 `0`；回滚阶段 `os.rename` 失败返回 `2` 并保留恢复现场。
    @Test("提交后清理失败不回滚且回滚失败返回 2 并保留恢复现场")
    func postCommitCleanupAndRollbackRenameFailure() async throws {
        let env = try CacheTestEnv()
        defer { env.cleanup() }

        try await env.saveFiles(bucket: "rb-bucket", key: "rb-v1", files: ["target.txt": "new-data"])
        let hookDir = try env.installRenameHook()

        // 1. 提交点 `journal.jsonl` 删除后清理事务目录遇 `PermissionError`，已提交目标文件不回滚且返回 0
        try env.writeFile("target.txt", content: "before-commit")
        let postCommit = try await env.restore(bucket: "rb-bucket", key: "rb-v1", hook: (hookDir, "post_commit_cleanup_perm"))
        #expect(postCommit.status == 0)
        #expect(try env.outputValue() == "cache-hit=true")
        #expect(try env.readFile("target.txt") == "new-data")

        for leftover in try env.transactionDirs() {
            try? FileManager.default.removeItem(at: leftover)
        }

        // 2. 回滚阶段 `os.rename(backup, target)` 遇 `PermissionError` 返回 2 并保留恢复现场
        try env.writeFile("target.txt", content: "original-data")
        let rbFail = try await env.restore(bucket: "rb-bucket", key: "rb-v1", hook: (hookDir, "rollback_perm"))
        let txnDir = try #require(try env.transactionDirs().first)
        #expect(rbFail.status == 2)
        #expect(rbFail.error.contains(txnDir.lastPathComponent))
        #expect(env.hasEntry("\(txnDir.lastPathComponent)/PRESERVE_RECOVERY"))
        #expect(env.hasEntry("\(txnDir.lastPathComponent)/journal.jsonl"))
        #expect(try env.readFile("backup/item-0", under: txnDir) == "original-data")
    }
}

// MARK: - CacheTestEnv

/// 隔离本地缓存脚本测试现场。
private struct CacheTestEnv {
    static let scriptPath = ReleaseFixture.package.appending(path: "scripts/ci/local-cache.sh").path
    let root: URL
    let cacheRoot: URL
    let baseDir: URL
    let tmpDir: URL
    let githubOutput: URL

    /// 构造并初始化临时目录结构。
    init() throws {
        root = FileManager.default.temporaryDirectory
            .appending(path: "spooky-local-cache-test-\(UUID().uuidString)", directoryHint: .isDirectory)

        cacheRoot = root.appending(path: "mount/spooky-ci", directoryHint: .isDirectory)
        baseDir = root.appending(path: "base", directoryHint: .isDirectory)
        tmpDir = root.appending(path: "tmp", directoryHint: .isDirectory)
        githubOutput = root.appending(path: "github_output.txt")

        for dir in [cacheRoot.deletingLastPathComponent(), baseDir, tmpDir] {
            try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        }

        try Data().write(to: githubOutput)
    }

    /// 清理临时测试目录。
    func cleanup() {
        try? FileManager.default.removeItem(at: root)
    }

    /// 调用真实 `scripts/ci/local-cache.sh`。
    func runCache(_ arguments: [String], environment: [String: String] = [:]) async throws -> CommandResult {
        try Data().write(to: githubOutput)
        return try await ReleaseFixture.run(
            "/bin/bash",
            [Self.scriptPath] + arguments,
            in: root,
            environment: mergedEnv(environment)
        )
    }

    /// 便捷执行 `restore` 命令，可选注入 Python 测试钩子。
    func restore(
        bucket: String,
        key: String,
        prefix: String? = nil,
        into directory: URL? = nil,
        hook: (dir: URL, mode: String)? = nil,
        environment: [String: String] = [:]
    ) async throws -> CommandResult {
        var args = ["restore", "--bucket", bucket, "--key", key]

        if let prefix {
            args += ["--restore-prefix", prefix]
        }

        var merged = environment

        if let hook {
            merged["PYTHONPATH"] = hook.dir.path
            merged["SPOOKY_TEST_HOOK_MODE"] = hook.mode
        }

        args += ["--base", (directory ?? baseDir).path, "--output-key", "cache-hit"]
        return try await runCache(args, environment: merged)
    }

    /// 构造测试专用的环境变量字典。
    func mergedEnv(_ extra: [String: String]) -> [String: String] {
        ["SPOOKY_LOCAL_CACHE_DIR": cacheRoot.path, "TMPDIR": tmpDir.path, "GITHUB_OUTPUT": githubOutput.path]
            .merging(extra) { _, override in override }
    }

    /// 在指定目录下写入测试文件（默认写入 `baseDir`）。
    func writeFile(_ relativePath: String, content: String, under directory: URL? = nil) throws {
        let url = (directory ?? baseDir).appending(path: relativePath)
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try Data(content.utf8).write(to: url)
    }

    /// 读取指定目录下的测试文件内容（默认读取 `baseDir`）。
    func readFile(_ relativePath: String, under directory: URL? = nil) throws -> String {
        try String(contentsOf: (directory ?? baseDir).appending(path: relativePath), encoding: .utf8)
    }

    /// 判断 `baseDir` 下指定相对路径是否存在。
    func hasEntry(_ relativePath: String) -> Bool {
        FileManager.default.fileExists(atPath: baseDir.appending(path: relativePath).path)
    }

    /// 设置文件或目录的 POSIX 权限。
    func setMode(_ mode: Int, _ relativePath: String? = nil, at url: URL? = nil) throws {
        let target = url ?? baseDir.appending(path: relativePath ?? "")
        try FileManager.default.setAttributes([.posixPermissions: mode], ofItemAtPath: target.path)
    }

    /// 读取指定路径的 POSIX 权限。
    func mode(of url: URL) throws -> Int? {
        try FileManager.default.attributesOfItem(atPath: url.path)[.posixPermissions] as? Int
    }

    /// 布置末位只读 `zz_ro` 目录触发安装失败，验证回滚后保留原文件且无残留事务目录。
    func assertRollbackWithReadonlyTrigger(bucket: String, key: String, hookDir: URL) async throws -> CommandResult {
        try writeFile("zz_ro/keep.txt", content: "keep", under: baseDir)
        try setMode(0o555, "zz_ro")
        defer { try? setMode(0o755, "zz_ro") }

        let result = try await restore(bucket: bucket, key: key, hook: (hookDir, "sort_only"))
        #expect(try readFile("zz_ro/keep.txt", under: baseDir) == "keep")
        #expect(try transactionDirs().isEmpty)
        return result
    }

    /// 写入隔离夹具文件、软链接与目录权限后打包保存到指定缓存桶，并在结束后恢复临时目录权限。
    func saveFiles(
        bucket: String,
        key: String,
        files: [String: String] = [:],
        symlinks: [String: String] = [:],
        dirModes: [String: Int] = [:]
    ) async throws {
        let srcDir = root.appending(path: "src-\(UUID().uuidString)", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: srcDir, withIntermediateDirectories: true)

        for (relPath, content) in files {
            try writeFile(relPath, content: content, under: srcDir)
        }

        for (relPath, target) in symlinks {
            let linkURL = srcDir.appending(path: relPath)
            try FileManager.default.createDirectory(at: linkURL.deletingLastPathComponent(), withIntermediateDirectories: true)
            try FileManager.default.createSymbolicLink(atPath: linkURL.path, withDestinationPath: target)
        }

        for (relDir, perms) in dirModes {
            try setMode(perms, at: srcDir.appending(path: relDir))
        }

        defer {
            for relDir in dirModes.keys {
                try? setMode(0o755, at: srcDir.appending(path: relDir))
            }
        }

        let topEntries = try FileManager.default.contentsOfDirectory(atPath: srcDir.path).sorted()
        let result = try await runCache(["save", "--bucket", bucket, "--key", key, "--base", srcDir.path] + topEntries)
        #expect(result.status == 0, "\(result.error)")
    }

    /// 读取最后一行 `GITHUB_OUTPUT` 内容。
    func outputValue() throws -> String {
        let text = try String(contentsOf: githubOutput, encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines)
        return text.split(separator: "\n").last.map(String.init) ?? ""
    }

    /// 按条件查找指定桶内文件。
    func findInBucket(_ bucket: String, where predicate: (URL) -> Bool) -> URL? {
        let dir = cacheRoot.appending(path: bucket, directoryHint: .isDirectory)
        let items = (try? FileManager.default.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil)) ?? []
        return items.first(where: predicate)
    }

    /// 列出基准目录下的所有非隐藏条目。
    func baseEntries() throws -> [String] {
        try FileManager.default.contentsOfDirectory(atPath: baseDir.path)
    }

    /// 列出基准目录下所有残留的 `.spooky-cache-txn.*` 事务目录。
    func transactionDirs() throws -> [URL] {
        try FileManager.default.contentsOfDirectory(at: baseDir, includingPropertiesForKeys: nil)
            .filter { $0.lastPathComponent.hasPrefix(".spooky-cache-txn.") }
    }
}

// MARK: - Signal & Hook Helpers

extension CacheTestEnv {
    /// 启动子进程、等待 FIFO 就绪后发送 `SIGTERM`，并并发排空 stdout / stderr。
    private static func executeWithFifoSigterm(
        arguments: [String],
        readyFifo: URL,
        directory: URL,
        env: [String: String]
    ) throws -> CommandResult {
        let process = Process()
        let stdoutPipe = Pipe()
        let stderrPipe = Pipe()
        process.executableURL = URL(fileURLWithPath: "/bin/bash")
        process.arguments = [Self.scriptPath] + arguments
        process.currentDirectoryURL = directory
        process.environment = env
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = stdoutPipe
        process.standardError = stderrPipe
        process.terminationHandler = { _ in
            let wakeFd = open(readyFifo.path, O_WRONLY | O_NONBLOCK)

            if wakeFd >= 0 {
                close(wakeFd)
            }
        }
        try process.run()

        let fd = open(readyFifo.path, O_RDONLY)

        if fd >= 0 {
            var buf = [UInt8](repeating: 0, count: 64)
            _ = read(fd, &buf, buf.count)
            close(fd)
        }

        kill(process.processIdentifier, SIGTERM)

        let stdoutHandle = stdoutPipe.fileHandleForReading
        let stderrHandle = stderrPipe.fileHandleForReading
        let stdoutData = Mutex(Data())
        let stderrData = Mutex(Data())
        let group = DispatchGroup()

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

    /// 创建命名管道（FIFO），用于零延时进程就绪同步。
    func createFifo(named name: String) throws -> URL {
        let fifo = root.appending(path: name)
        guard mkfifo(fifo.path, 0o600) == 0 else {
            throw NSError(domain: NSPOSIXErrorDomain, code: Int(errno))
        }

        return fifo
    }

    /// 启动 `local-cache.sh`，待命名管道收到就绪信号后向外层 Bash 父进程发送 `SIGTERM` 并并发排空 stdout / stderr。
    func runCacheWithSigtermOnFifo(
        _ arguments: [String],
        readyFifo: URL,
        environment: [String: String] = [:]
    ) async throws -> CommandResult {
        try Data().write(to: githubOutput)
        let finalEnv = ProcessInfo.processInfo.environment.merging(mergedEnv(environment)) { _, override in override }
        return try await Task.detached { [finalEnv, root] in
            try Self.executeWithFifoSigterm(arguments: arguments, readyFifo: readyFifo, directory: root, env: finalEnv)
        }.value
    }

    /// 安装可控 `tar` 桩脚本。
    func installTarStub(name: String, body: String) throws -> URL {
        let binDir = root.appending(path: name, directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: binDir, withIntermediateDirectories: true)

        let tarURL = binDir.appending(path: "tar")
        try Data("#!/bin/bash\n\(body)\n".utf8).write(to: tarURL)
        try setMode(0o755, at: tarURL)
        return binDir
    }

    /// 写出仅作用于 `install_extracted_tree` 进程的 Python `sitecustomize.py` 注入钩子。
    func installRenameHook() throws -> URL {
        let hookDir = root.appending(path: "pyhook", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: hookDir, withIntermediateDirectories: true)

        let script = """
            import errno, os, select, shutil, signal, sys
            if len(sys.argv) == 3 and os.path.basename(sys.argv[1]).startswith(".spooky-cache-txn."):
                _mode = os.environ.get("SPOOKY_TEST_HOOK_MODE", "")
                _r_ren, _r_scan, _r_rm, _seen = os.rename, os.scandir, shutil.rmtree, False
                class _SortedScandir:
                    def __init__(self, p): self._it = iter(sorted(_r_scan(p), key=lambda e: e.name))
                    def __iter__(self): return self._it
                    def __next__(self): return next(self._it)
                    def __enter__(self): return self._it
                    def __exit__(self, *a): return False
                    def close(self): pass
                def _hooked_rmtree(path, *a, **kw):
                    if _mode == "post_commit_cleanup_perm" and os.path.basename(path).startswith(".spooky-cache-txn.") and not os.path.lexists(os.path.join(path, "journal.jsonl")):
                        raise PermissionError(errno.EACCES, "post-commit cleanup fail", path)
                    return _r_rm(path, *a, **kw)
                def _hooked_rename(src, dst, *a, **kw):
                    global _seen
                    sp, dp = os.path.basename(os.path.dirname(src)), os.path.basename(os.path.dirname(dst))
                    if _mode == "rollback_perm" and _seen and sp == "backup": raise PermissionError(errno.EACCES, "rollback fail", dst)
                    if _mode == "rollback_perm" and _seen and dp != "backup": raise PermissionError(errno.EACCES, "install fail", dst)
                    _r_ren(src, dst, *a, **kw)
                    if dp == "backup":
                        _seen = True
                        if _mode == "signal_term": os.kill(os.getpid(), signal.SIGTERM)
                        elif _mode == "signal_int": os.kill(os.getpid(), signal.SIGINT)
                        elif _mode == "sigkill": os.kill(os.getpid(), signal.SIGKILL)
                        elif _mode == "wait_fifo_signal":
                            rf, wf = os.pipe()
                            os.set_blocking(wf, False); os.set_blocking(rf, False); signal.set_wakeup_fd(wf)
                            with open(os.environ["SPOOKY_TEST_READY_FIFO"], "w") as f: f.write("ready\\n")
                            select.select([rf], [], []); signal.set_wakeup_fd(-1); os.close(rf); os.close(wf)
                os.scandir, os.rename, shutil.rmtree = _SortedScandir, _hooked_rename, _hooked_rmtree
            """

        try Data(script.utf8).write(to: hookDir.appending(path: "sitecustomize.py"))
        return hookDir
    }
}
