import Foundation
import Testing

// MARK: - RustBuildCacheScriptsTests

/// `scripts/ci/prune-rust-target.sh` 与 `scripts/rust/build-rust.sh` 的缓存淘汰与增量失效测试。
@Suite("Rust 构建与目标清理脚本测试")
struct RustBuildCacheScriptsTests {

    /// `prune-rust-target.sh` 对 Cargo 1.100.1 六类单元目录、`incremental/` 与 `tmp/` 独立淘汰，
    /// 每类各自保留最新 3 个哈希目录且互不挤占。
    @Test("prune-rust-target 按类别独立保留最新三个哈希并清理 tmp")
    func pruneRustTargetKeepsThreeNewestPerCategory() async throws {
        let root = FileManager.default.temporaryDirectory
            .appending(path: "spooky-prune-target-\(UUID().uuidString)", directoryHint: .isDirectory)
        defer { try? FileManager.default.removeItem(at: root) }

        let targetDir = root.appending(path: "target", directoryHint: .isDirectory)
        let buildCrateDir = targetDir.appending(path: "debug/build/demo_crate", directoryHint: .isDirectory)
        let incrementalDir = targetDir.appending(path: "debug/incremental", directoryHint: .isDirectory)
        let tmpDir = targetDir.appending(path: "tmp", directoryHint: .isDirectory)

        try FileManager.default.createDirectory(at: buildCrateDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: incrementalDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: tmpDir, withIntermediateDirectories: true)
        try Data("junk".utf8).write(to: tmpDir.appending(path: "junk.txt"))

        let categories: [(prefix: String, kind: PruneUnitKind)] = [
            ("111111111111110", .libCodegen),
            ("222222222222220", .libMeta),
            ("333333333333330", .testCodegen("demo")),
            ("444444444444440", .binCodegen),
            ("555555555555550", .runBuildScript),
            ("666666666666660", .buildScript),
        ]

        let baseEpoch: TimeInterval = 1_700_000_000

        for (prefix, kind) in categories {
            try createUnitHistory(under: buildCrateDir, prefix: prefix, kind: kind, baseEpoch: baseEpoch)
        }

        for index in 1 ... 4 {
            let incDir = incrementalDir.appending(path: "demo_crate-inc0\(index)", directoryHint: .isDirectory)
            let mtime = Date(timeIntervalSince1970: baseEpoch + Double(index * 100))
            try FileManager.default.createDirectory(at: incDir, withIntermediateDirectories: true)
            try Data("inc".utf8).write(to: incDir.appending(path: "session.lock"))
            try setTreeModificationDate(mtime, at: incDir)
        }

        let script = ReleaseFixture.package.appending(path: "scripts/ci/prune-rust-target.sh").path
        let result = try await ReleaseFixture.run("/bin/bash", [script, targetDir.path], in: root)
        #expect(result.status == 0, "\(result.error)")

        for (prefix, _) in categories {
            #expect(!FileManager.default.fileExists(atPath: buildCrateDir.appending(path: "\(prefix)1").path))

            for index in 2 ... 4 {
                #expect(FileManager.default.fileExists(atPath: buildCrateDir.appending(path: "\(prefix)\(index)").path))
            }
        }

        #expect(!FileManager.default.fileExists(atPath: incrementalDir.appending(path: "demo_crate-inc01").path))

        for index in 2 ... 4 {
            #expect(FileManager.default.fileExists(atPath: incrementalDir.appending(path: "demo_crate-inc0\(index)").path))
        }

        #expect(!FileManager.default.fileExists(atPath: tmpDir.path))
    }

    /// 同一 crate 下多个不同集成测试 target 各自独立保留最新 3 个哈希，
    /// 同时正确清理三元组目录下的 `build/`、`deps/` 与旧版一级 `build/<crate>-<16-hex>`。
    @Test("prune-rust-target 隔离同 crate 多测试 target 并清理三元组 deps 与旧版 build")
    func pruneRustTargetIsolatesTestTargetsAndTripleDirs() async throws {
        let root = FileManager.default.temporaryDirectory
            .appending(path: "spooky-prune-triple-\(UUID().uuidString)", directoryHint: .isDirectory)
        defer { try? FileManager.default.removeItem(at: root) }

        let targetDir = root.appending(path: "target", directoryHint: .isDirectory)
        let tripleBuildDir = targetDir.appending(path: "aarch64-apple-darwin/debug/build", directoryHint: .isDirectory)
        let callbackDir = tripleBuildDir.appending(path: "spooky_callback", directoryHint: .isDirectory)
        let depsDir = targetDir.appending(path: "aarch64-apple-darwin/debug/deps", directoryHint: .isDirectory)

        try FileManager.default.createDirectory(at: callbackDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: depsDir, withIntermediateDirectories: true)

        let baseEpoch: TimeInterval = 1_700_000_000
        let testTargets: [(prefix: String, name: String)] = [
            ("aaaa00000000000", "unit"),
            ("bbbb00000000000", "e2e"),
            ("cccc00000000000", "editor"),
        ]

        for (prefix, name) in testTargets {
            try createUnitHistory(
                under: callbackDir,
                prefix: prefix,
                kind: .testCodegen(name),
                baseEpoch: baseEpoch
            )
        }

        try populateDepsAndLegacyFixtures(
            tripleBuildDir: tripleBuildDir,
            depsDir: depsDir,
            baseEpoch: baseEpoch
        )

        let script = ReleaseFixture.package.appending(path: "scripts/ci/prune-rust-target.sh").path
        let result = try await ReleaseFixture.run("/bin/bash", [script, targetDir.path], in: root)
        #expect(result.status == 0, "\(result.error)")

        for (prefix, _) in testTargets {
            #expect(!FileManager.default.fileExists(atPath: callbackDir.appending(path: "\(prefix)1").path))

            for index in 2 ... 4 {
                #expect(FileManager.default.fileExists(atPath: callbackDir.appending(path: "\(prefix)\(index)").path))
            }
        }

        #expect(!FileManager.default.fileExists(atPath: depsDir.appending(path: "libdemo-0000000000000001.rlib").path))
        #expect(FileManager.default.fileExists(atPath: depsDir.appending(path: "libdemo-0000000000000002.rlib").path))
        #expect(!FileManager.default.fileExists(atPath: depsDir.appending(path: "demo_bin-1000000000000001").path))
        #expect(FileManager.default.fileExists(atPath: depsDir.appending(path: "demo_bin-1000000000000002").path))
        #expect(!FileManager.default.fileExists(atPath: tripleBuildDir.appending(path: "legacy_pkg-2000000000000001").path))
        #expect(FileManager.default.fileExists(atPath: tripleBuildDir.appending(path: "legacy_pkg-2000000000000002").path))
    }
}

// MARK: - Build Rust Cache Tests

extension RustBuildCacheScriptsTests {
    /// `SPOOKY_RUST_PREBUILT=1` 在原路径与跨路径工作区副本均直接命中跳过，且 `.profile` 4 个字段逐字节一致。
    @Test("build-rust 跨路径拷贝 Generated 后预构建命中且 .profile 全文一致")
    func buildRustPrebuiltHitAcrossDifferentWorkspacePaths() async throws {
        let env = try BuildStubEnv()
        defer { env.cleanup() }

        let initial = try await env.runBuild(in: env.workRoot)
        #expect(initial.status == 0, "\(initial.error)")
        _ = try env.consumeLog()

        let baselineSnapshot = try env.snapshotGenerated(in: env.workRoot)
        #expect(baselineSnapshot["SpookyCoreBindings/SpookyCoreFFI_03.swift"] != nil)
        #expect(baselineSnapshot["SpookyCoreBindings/SpookyCoreFFI_15.swift"] != nil)

        // 1. 原路径预构建直接命中跳过
        let prebuiltHit = try await env.runBuild(in: env.workRoot, environment: ["SPOOKY_RUST_PREBUILT": "1"])
        #expect(prebuiltHit.status == 0, "\(prebuiltHit.error)")
        #expect(try env.consumeLog().isEmpty)

        // 2. 二次增量运行仅跑 cargo build，跳过 bindgen 与分片
        let incrementalHit = try await env.runBuild(in: env.workRoot)
        #expect(incrementalHit.status == 0, "\(incrementalHit.error)")

        let incrementalCalls = try env.consumeLog()
        #expect(incrementalCalls.contains("cargo build -p spooky-ffi -p spooky-callback"))
        #expect(!incrementalCalls.contains("uniffi-bindgen generate"))
        #expect(!incrementalCalls.contains("run-slim-bundle finalize-bindings"))

        // 3. 拷贝至完全不同路径的工作区副本后预构建仍命中，且 4 字段 `.profile` 全文逐字节一致
        let otherRoot = env.root.appending(path: "nested/other-workspace", directoryHint: .isDirectory)
        try BuildStubEnv.copyInputs(from: env.workRoot, to: otherRoot)
        try FileManager.default.copyItem(
            at: env.workRoot.appending(path: "Generated"),
            to: otherRoot.appending(path: "Generated")
        )

        let crossPathHit = try await env.runBuild(in: otherRoot, environment: ["SPOOKY_RUST_PREBUILT": "1"])
        #expect(crossPathHit.status == 0, "\(crossPathHit.error)")
        #expect(try env.consumeLog().isEmpty)

        let originalProfile = try Data(contentsOf: env.workRoot.appending(path: "Generated/.profile"))
        let copiedProfile = try Data(contentsOf: otherRoot.appending(path: "Generated/.profile"))
        let profileFields = String(decoding: originalProfile, as: UTF8.self)
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .split(separator: " ")

        #expect(profileFields.count == 4)
        #expect(originalProfile == copiedProfile)
    }

    /// 篡改分片、修改 `Cargo.toml` / `uniffi-bindgen` / `slim-bundle.swift`、切换调试信息开关或旧版 `.profile` 均触发精确重建。
    @Test("build-rust 多维度失效重建与全新无缓存构建字节一致")
    func buildRustInvalidationAndByteIdenticalRebuild() async throws {
        let env = try BuildStubEnv()
        defer { env.cleanup() }

        #expect(try await env.runBuild(in: env.workRoot).status == 0)
        _ = try env.consumeLog()
        let baselineSnapshot = try env.snapshotGenerated(in: env.workRoot)

        // 1. 篡改分片或混入多余 `.swift` 文件均拒绝预构建命中，重建后自动清理多余文件
        let shard03 = env.workRoot.appending(path: "Generated/SpookyCoreBindings/SpookyCoreFFI_03.swift")
        try Data("// tampered\n".utf8).write(to: shard03)
        #expect(try await env.runBuild(in: env.workRoot, environment: ["SPOOKY_RUST_PREBUILT": "1"]).status == 0)
        #expect(try env.consumeLog().contains("run-slim-bundle finalize-bindings"))
        #expect(try env.snapshotGenerated(in: env.workRoot) == baselineSnapshot)

        let extraSwift = env.workRoot.appending(path: "Generated/SpookyCoreBindings/Extra.swift")
        try Data("// extra\n".utf8).write(to: extraSwift)
        #expect(try await env.runBuild(in: env.workRoot, environment: ["SPOOKY_RUST_PREBUILT": "1"]).status == 0)
        #expect(try env.consumeLog().contains("run-slim-bundle finalize-bindings"))
        #expect(!FileManager.default.fileExists(atPath: extraSwift.path))
        #expect(try env.snapshotGenerated(in: env.workRoot) == baselineSnapshot)

        // 2. 修改 Cargo.toml 与 uniffi-bindgen 源码均触发工具链重建
        try Data("[workspace]\nmembers = [\"crates/spooky-ffi\", \"v2\"]\n".utf8)
            .write(to: env.workRoot.appending(path: "Cargo.toml"))
        #expect(try await env.runBuild(in: env.workRoot, environment: ["SPOOKY_RUST_PREBUILT": "1"]).status == 0)
        #expect(try env.consumeLog().contains("cargo build --quiet -p uniffi-bindgen"))
        try await assertMatchesFreshBuild(in: env)

        try Data("fn main() { /* v2 */ }\n".utf8)
            .write(to: env.workRoot.appending(path: "crates/uniffi-bindgen/src/main.rs"))
        #expect(try await env.runBuild(in: env.workRoot, environment: ["SPOOKY_RUST_PREBUILT": "1"]).status == 0)
        #expect(try env.consumeLog().contains("cargo build --quiet -p uniffi-bindgen"))
        try await assertMatchesFreshBuild(in: env)

        // 3. 修改 slim-bundle.swift 与 CARGO_PROFILE_DEV_DEBUG 均触发流水线失效重建
        try Data("// slim-bundle v2\n".utf8)
            .write(to: env.workRoot.appending(path: "scripts/bundle/slim-bundle.swift"))
        #expect(try await env.runBuild(in: env.workRoot, environment: ["SPOOKY_RUST_PREBUILT": "1"]).status == 0)
        #expect(try env.consumeLog().contains("run-slim-bundle finalize-bindings"))
        try await assertMatchesFreshBuild(in: env)

        let devDebugEnv = ["SPOOKY_RUST_PREBUILT": "1", "CARGO_PROFILE_DEV_DEBUG": "false"]
        #expect(try await env.runBuild(in: env.workRoot, environment: devDebugEnv).status == 0)
        #expect(try env.consumeLog().contains("cargo build -p spooky-ffi -p spooky-callback"))
        try await assertMatchesFreshBuild(in: env, environment: ["CARGO_PROFILE_DEV_DEBUG": "false"])

        // 4. 回退旧版单字段 `.profile` 触发修复，且清空目录重建产出完全一致
        try Data("debug-\(env.expectedSlice)\n".utf8).write(to: env.workRoot.appending(path: "Generated/.profile"))
        #expect(try await env.runBuild(in: env.workRoot, environment: ["SPOOKY_RUST_PREBUILT": "1"]).status == 0)
        #expect(try env.consumeLog().contains("cargo build -p spooky-ffi -p spooky-callback"))
        try await assertMatchesFreshBuild(in: env)

        // 5. 变更 MACOSX_DEPLOYMENT_TARGET 触发预构建失效与重建，且产出与全新构建逐字节一致
        let deploymentEnv = ["SPOOKY_RUST_PREBUILT": "1", "MACOSX_DEPLOYMENT_TARGET": "15.4"]
        let deploymentRebuild = try await env.runBuild(in: env.workRoot, environment: deploymentEnv)
        #expect(deploymentRebuild.status == 0, "\(deploymentRebuild.error)")

        let deploymentLog = try env.consumeLog()
        #expect(deploymentLog.contains("cargo build -p spooky-ffi -p spooky-callback"))
        #expect(deploymentLog.contains("env:MACOSX_DEPLOYMENT_TARGET=15.4"))
        #expect(deploymentLog.contains("run-slim-bundle finalize-bindings"))
        try await assertMatchesFreshBuild(in: env, environment: ["MACOSX_DEPLOYMENT_TARGET": "15.4"])
    }

    /// `--arch x86_64` 与 `--arch arm64` 显式跨架构构建、旧 slice 清理、双架构双向切换与非法参数拒绝。
    @Test("build-rust 跨架构构建、双向切换清理旧 slice 与非法架构拒绝")
    func buildRustCrossArchitectureSwitchingAndValidation() async throws {
        let env = try BuildStubEnv()
        defer { env.cleanup() }

        let xcframeworkDir = env.workRoot.appending(
            path: "Generated/SpookyCoreFFI.xcframework",
            directoryHint: .isDirectory
        )
        let arm64SliceDir = xcframeworkDir.appending(path: "macos-arm64", directoryHint: .isDirectory)
        let x86_64SliceDir = xcframeworkDir.appending(path: "macos-x86_64", directoryHint: .isDirectory)
        let infoPlistURL = xcframeworkDir.appending(path: "Info.plist")
        let profileURL = env.workRoot.appending(path: "Generated/.profile")

        // 1. 显式构建 x86_64 release：校验 cargo 参数、默认 MACOSX_DEPLOYMENT_TARGET=15.0、slice 目录与 Info.plist。
        let x86Args = ["--profile", "release", "--arch", "x86_64"]
        let x86Result = try await env.runBuild(in: env.workRoot, arguments: x86Args)
        #expect(x86Result.status == 0, "\(x86Result.error)")

        let x86Log = try env.consumeLog()
        #expect(x86Log.contains("env:MACOSX_DEPLOYMENT_TARGET=15.0"))
        #expect(x86Log.contains("run-slim-bundle allow-dead-strip"))

        #if arch(arm64)
        #expect(x86Log.contains("cargo build -p spooky-ffi -p spooky-callback --target x86_64-apple-darwin --release"))
        #else
        #expect(x86Log.contains("cargo build -p spooky-ffi -p spooky-callback --release"))
        #endif

        #expect(FileManager.default.fileExists(atPath: x86_64SliceDir.appending(path: "libspooky_ffi.a").path))
        #expect(!FileManager.default.fileExists(atPath: arm64SliceDir.path))
        #expect(try String(contentsOf: infoPlistURL, encoding: .utf8).contains("<string>x86_64</string>"))
        #expect(try String(contentsOf: profileURL, encoding: .utf8).hasPrefix("release-macos-x86_64 "))
        try await assertMatchesFreshBuild(in: env, arguments: x86Args)

        // 2. 切换构建 arm64 release：自动清理残留的 macos-x86_64 slice，且产出与全新 arm64 构建逐字节一致。
        let arm64Args = ["--profile", "release", "--arch", "arm64"]
        let arm64Result = try await env.runBuild(in: env.workRoot, arguments: arm64Args)
        #expect(arm64Result.status == 0, "\(arm64Result.error)")

        let arm64Log = try env.consumeLog()
        #expect(arm64Log.contains("env:MACOSX_DEPLOYMENT_TARGET=15.0"))

        #if arch(arm64)
        #expect(arm64Log.contains("cargo build -p spooky-ffi -p spooky-callback --release"))
        #else
        let expectedArm64Cargo =
            "cargo build -p spooky-ffi -p spooky-callback --target aarch64-apple-darwin --release"
        #expect(arm64Log.contains(expectedArm64Cargo))
        #endif

        #expect(FileManager.default.fileExists(atPath: arm64SliceDir.appending(path: "libspooky_ffi.a").path))
        #expect(!FileManager.default.fileExists(atPath: x86_64SliceDir.path))
        #expect(try String(contentsOf: infoPlistURL, encoding: .utf8).contains("<string>arm64</string>"))
        #expect(try String(contentsOf: profileURL, encoding: .utf8).hasPrefix("release-macos-arm64 "))
        try await assertMatchesFreshBuild(in: env, arguments: arm64Args)

        // 3. 切回 x86_64 release（即便开启 SPOOKY_RUST_PREBUILT=1 也不得误命中 arm64 缓存），产出与全新构建一致。
        let switchBack = try await env.runBuild(
            in: env.workRoot,
            arguments: x86Args,
            environment: ["SPOOKY_RUST_PREBUILT": "1"]
        )
        #expect(switchBack.status == 0, "\(switchBack.error)")
        #expect(FileManager.default.fileExists(atPath: x86_64SliceDir.appending(path: "libspooky_ffi.a").path))
        #expect(!FileManager.default.fileExists(atPath: arm64SliceDir.path))
        #expect(try String(contentsOf: profileURL, encoding: .utf8).hasPrefix("release-macos-x86_64 "))
        try await assertMatchesFreshBuild(in: env, arguments: x86Args)

        // 4. 非法 --arch 值与缺失参数均以非零退出并输出明确中文报错。
        let invalidArch = try await env.runBuild(in: env.workRoot, arguments: ["--arch", "universal"])
        #expect(invalidArch.status != 0)
        #expect(invalidArch.error.contains("不支持的 --arch 值"))
        #expect(invalidArch.error.contains("arm64、x86_64 或 native"))

        let missingArch = try await env.runBuild(in: env.workRoot, arguments: ["--arch"])
        #expect(missingArch.status != 0)
        #expect(missingArch.error.contains("--arch 需要指定 arm64、x86_64 或 native"))
    }

    /// 核对当前工作区 `Generated/` 全部生成产物（含 `.profile`）与全新无缓存构建产出逐字节一致。
    private func assertMatchesFreshBuild(
        in env: BuildStubEnv,
        arguments: [String] = ["--profile", "debug"],
        environment: [String: String] = [:]
    ) async throws {
        let actual = try env.snapshotGenerated(in: env.workRoot)
        let fresh = try await env.runFreshBuild(
            copyingFrom: env.workRoot,
            arguments: arguments,
            environment: environment
        )

        let allKeys = Set(actual.keys).union(fresh.keys).sorted()
        let mismatched = allKeys.filter { actual[$0] != fresh[$0] }
        #expect(mismatched.isEmpty, "差异文件：\(mismatched)")
    }
}

// MARK: - Prune Helpers

extension RustBuildCacheScriptsTests {
    /// Cargo 1.100.1 编译单元目录结构。
    private enum PruneUnitKind {
        case libCodegen
        case libMeta
        case testCodegen(String)
        case binCodegen
        case runBuildScript
        case buildScript
    }

    /// 在指定 crate 目录下创建 4 个不同时间戳的 16 位哈希单元目录。
    private func createUnitHistory(
        under crateDir: URL,
        prefix: String,
        kind: PruneUnitKind,
        baseEpoch: TimeInterval
    ) throws {
        for index in 1 ... 4 {
            let unitDir = crateDir.appending(path: "\(prefix)\(index)", directoryHint: .isDirectory)
            let mtime = Date(timeIntervalSince1970: baseEpoch + Double(index * 100))
            try createBuildUnit(at: unitDir, kind: kind, mtime: mtime)
        }
    }

    /// 填充三元组目录下的 `deps/` 与旧版一级 `build/<crate>-<16-hex>` 夹具。
    private func populateDepsAndLegacyFixtures(
        tripleBuildDir: URL,
        depsDir: URL,
        baseEpoch: TimeInterval
    ) throws {
        for index in 1 ... 4 {
            let mtime = Date(timeIntervalSince1970: baseEpoch + Double(index * 100))
            let rlib = depsDir.appending(path: "libdemo-000000000000000\(index).rlib")
            let bin = depsDir.appending(path: "demo_bin-100000000000000\(index)")
            try Data("lib".utf8).write(to: rlib)
            try Data("bin".utf8).write(to: bin)
            try FileManager.default.setAttributes([.modificationDate: mtime], ofItemAtPath: rlib.path)
            try FileManager.default.setAttributes([.modificationDate: mtime], ofItemAtPath: bin.path)

            let legacyDir = tripleBuildDir.appending(path: "legacy_pkg-200000000000000\(index)", directoryHint: .isDirectory)
            let outDir = legacyDir.appending(path: "out", directoryHint: .isDirectory)
            try FileManager.default.createDirectory(at: outDir, withIntermediateDirectories: true)
            try Data("out".utf8).write(to: outDir.appending(path: "generated.rs"))
            try setTreeModificationDate(mtime, at: legacyDir)
        }
    }

    /// 按 Cargo 1.100.1 目录布局创建单个 16 位哈希单元目录并设置统一修改时间。
    private func createBuildUnit(at unitDir: URL, kind: PruneUnitKind, mtime: Date) throws {
        let fpDir = unitDir.appending(path: "fingerprint", directoryHint: .isDirectory)
        let outDir = unitDir.appending(path: "out", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: fpDir, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: outDir, withIntermediateDirectories: true)

        switch kind {
        case .libCodegen:
            try Data("fp".utf8).write(to: fpDir.appending(path: "lib-demo"))
            try Data("obj".utf8).write(to: outDir.appending(path: "libdemo.rlib"))

        case .libMeta:
            try Data("fp".utf8).write(to: fpDir.appending(path: "lib-demo"))
            try Data("rmeta".utf8).write(to: outDir.appending(path: "libdemo.rmeta"))
            try Data("dep".utf8).write(to: outDir.appending(path: "libdemo.d"))

        case .testCodegen(let targetName):
            try Data("fp".utf8).write(to: fpDir.appending(path: "test-\(targetName)"))
            try Data("dep".utf8).write(to: fpDir.appending(path: "dep-test-\(targetName)"))
            try Data("{}".utf8).write(to: fpDir.appending(path: "test-\(targetName).json"))
            try Data("bin".utf8).write(to: outDir.appending(path: "\(targetName)_test"))

        case .binCodegen:
            try Data("fp".utf8).write(to: fpDir.appending(path: "bin-demo"))
            try Data("bin".utf8).write(to: outDir.appending(path: "demo_bin"))

        case .runBuildScript:
            let runDir = unitDir.appending(path: "run", directoryHint: .isDirectory)
            try FileManager.default.createDirectory(at: runDir, withIntermediateDirectories: true)
            try Data("fp".utf8).write(to: fpDir.appending(path: "run-build-script-demo"))
            try Data("out".utf8).write(to: runDir.appending(path: "output"))

        case .buildScript:
            try Data("fp".utf8).write(to: fpDir.appending(path: "build-script-build"))
            try Data("bin".utf8).write(to: outDir.appending(path: "build_script_build"))
        }

        try setTreeModificationDate(mtime, at: unitDir)
    }

    /// 递归设置目录树内全部文件与子目录的修改时间。
    private func setTreeModificationDate(_ date: Date, at rootDir: URL) throws {
        let subpaths = try FileManager.default.subpathsOfDirectory(atPath: rootDir.path)

        for relPath in subpaths.reversed() {
            let item = rootDir.appending(path: relPath)
            try FileManager.default.setAttributes([.modificationDate: date], ofItemAtPath: item.path)
        }

        try FileManager.default.setAttributes([.modificationDate: date], ofItemAtPath: rootDir.path)
    }
}

// MARK: - BuildStubEnv

/// 隔离 `build-rust.sh` 测试现场与轻量工具桩。
private struct BuildStubEnv {
    /// 独立临时根目录。
    let root: URL

    /// 主工作区副本根目录。
    let workRoot: URL

    /// 工具桩目录。
    let binDir: URL

    /// 工具调用日志文件。
    let logFile: URL

    /// 本机期望切片名。
    let expectedSlice: String

    /// 构造包含真实 `build-rust.sh` 与轻量工具桩的隔离工作区。
    init() throws {
        root = FileManager.default.temporaryDirectory
            .appending(path: "spooky-build-rust-test-\(UUID().uuidString)", directoryHint: .isDirectory)

        workRoot = root.appending(path: "work", directoryHint: .isDirectory)
        binDir = root.appending(path: "bin", directoryHint: .isDirectory)
        logFile = root.appending(path: "stub.log")

        #if arch(arm64)
        expectedSlice = "macos-arm64"
        #else
        expectedSlice = "macos-x86_64"
        #endif

        try FileManager.default.createDirectory(at: binDir, withIntermediateDirectories: true)
        try Data().write(to: logFile)
        try Self.populateRepoSkeleton(at: workRoot)
        try Self.installStubBinaries(into: binDir)
    }

    /// 复制工作区输入文件到全新空白目录以执行对照或跨路径构建。
    static func copyInputs(from sourceRoot: URL, to destRoot: URL) throws {
        try FileManager.default.createDirectory(at: destRoot, withIntermediateDirectories: true)

        for relDir in ["scripts", "crates"] {
            try FileManager.default.copyItem(
                at: sourceRoot.appending(path: relDir),
                to: destRoot.appending(path: relDir)
            )
        }

        for fileName in ["Cargo.toml", "Cargo.lock"] {
            try FileManager.default.copyItem(
                at: sourceRoot.appending(path: fileName),
                to: destRoot.appending(path: fileName)
            )
        }
    }

    /// 清理临时目录。
    func cleanup() {
        try? FileManager.default.removeItem(at: root)
    }

    /// 读取并清空当前调用日志。
    func consumeLog() throws -> String {
        let content = try String(contentsOf: logFile, encoding: .utf8)
        try Data().write(to: logFile)
        return content
    }

    /// 在指定工作区运行 `scripts/rust/build-rust.sh`。
    func runBuild(
        in repoDir: URL,
        arguments: [String] = ["--profile", "debug"],
        environment: [String: String] = [:]
    ) async throws -> CommandResult {
        let script = repoDir.appending(path: "scripts/rust/build-rust.sh").path
        let basePath = ProcessInfo.processInfo.environment["PATH"] ?? "/usr/bin:/bin"

        var envVars: [String: String] = [
            "PATH": binDir.path + ":" + basePath,
            "STUB_LOG": logFile.path,
        ]

        for (key, value) in environment {
            envVars[key] = value
        }

        return try await ReleaseFixture.run("/bin/bash", [script] + arguments, in: repoDir, environment: envVars)
    }

    /// 使用当前输入在全新的空白目录执行无缓存构建，返回 `Generated/` 全部文件字节快照。
    func runFreshBuild(
        copyingFrom sourceRoot: URL,
        arguments: [String] = ["--profile", "debug"],
        environment: [String: String] = [:]
    ) async throws -> [String: Data] {
        let freshRoot = root.appending(path: "fresh-\(UUID().uuidString)", directoryHint: .isDirectory)
        try Self.copyInputs(from: sourceRoot, to: freshRoot)

        let result = try await runBuild(in: freshRoot, arguments: arguments, environment: environment)
        #expect(result.status == 0, "\(result.error)")
        _ = try? consumeLog()

        return try snapshotGenerated(in: freshRoot)
    }

    /// 收集 `Generated/` 下全部文件的相对路径与精确字节内容。
    func snapshotGenerated(in repoDir: URL) throws -> [String: Data] {
        let generatedDir = repoDir.appending(path: "Generated", directoryHint: .isDirectory)
        let subpaths = try FileManager.default.subpathsOfDirectory(atPath: generatedDir.path).sorted()
        var snapshot: [String: Data] = [:]

        for relPath in subpaths {
            let url = generatedDir.appending(path: relPath)
            let isDir = try url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory ?? false

            if !isDir {
                snapshot[relPath] = try Data(contentsOf: url)
            }
        }

        return snapshot
    }
}

// MARK: - BuildStubEnv Fixtures

extension BuildStubEnv {
    /// 写入最小 Rust 工程骨架、真实 `build-rust.sh` 与可控 `run-slim-bundle.sh` 桩。
    private static func populateRepoSkeleton(at repoDir: URL) throws {
        let scriptsRust = repoDir.appending(path: "scripts/rust", directoryHint: .isDirectory)
        let scriptsBundle = repoDir.appending(path: "scripts/bundle", directoryHint: .isDirectory)
        let bindgenSrc = repoDir.appending(path: "crates/uniffi-bindgen/src", directoryHint: .isDirectory)

        try FileManager.default.createDirectory(at: scriptsRust, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: scriptsBundle, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: bindgenSrc, withIntermediateDirectories: true)

        try FileManager.default.copyItem(
            at: ReleaseFixture.package.appending(path: "scripts/rust/build-rust.sh"),
            to: scriptsRust.appending(path: "build-rust.sh")
        )

        try Data("[workspace]\nmembers = [\"crates/spooky-ffi\"]\n".utf8)
            .write(to: repoDir.appending(path: "Cargo.toml"))
        try Data("version = 3\n".utf8).write(to: repoDir.appending(path: "Cargo.lock"))
        try Data("[package]\nname = \"uniffi-bindgen\"\n".utf8)
            .write(to: repoDir.appending(path: "crates/uniffi-bindgen/Cargo.toml"))
        try Data("fn main() {}\n".utf8).write(to: bindgenSrc.appending(path: "main.rs"))
        try Data("// slim-bundle v1\n".utf8).write(to: scriptsBundle.appending(path: "slim-bundle.swift"))

        let slimStub = """
            #!/bin/bash
            set -euo pipefail
            echo "run-slim-bundle $*" >> "$STUB_LOG"

            case "$1" in
                finalize-bindings)
                    input_swift="$2"
                    shards_dir="$3"
                    mkdir -p "$shards_dir"
                    for idx in $(seq 0 15); do
                        printf -v name 'SpookyCoreFFI_%02d.swift' "$idx"
                        {
                            printf '// shard %02d\\n' "$idx"
                            cat "$input_swift"
                        } > "$shards_dir/$name"
                    done
                    ;;
                allow-dead-strip)
                    ;;
            esac
            """

        let slimURL = scriptsBundle.appending(path: "run-slim-bundle.sh")
        try Data(slimStub.utf8).write(to: slimURL)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: slimURL.path)
    }

    /// 在工具桩目录安装轻量 `rustc`、`xcrun` 与 `cargo` 脚本。
    private static func installStubBinaries(into binDir: URL) throws {
        let rustcStub = "#!/bin/bash\nprintf 'rustc 1.100.1 (stub)\\nhost: aarch64-apple-darwin\\n'\n"
        let xcrunStub = """
            #!/bin/bash
            if [[ "${1:-}" == "swiftc" ]]; then echo "Apple Swift version 6.2 (stub)"; exit 0; fi
            if [[ "${1:-}" == "strip" ]]; then exit 0; fi
            exec /usr/bin/xcrun "$@"
            """

        let cargoStub = """
            #!/bin/bash
            set -euo pipefail
            echo "cargo $*" >> "$STUB_LOG"
            echo "env:MACOSX_DEPLOYMENT_TARGET=${MACOSX_DEPLOYMENT_TARGET:-}" >> "$STUB_LOG"
            if [[ "$*" == *"uniffi-bindgen"* ]]; then
                mkdir -p target/debug
                cat > target/debug/uniffi-bindgen <<'BINDGEN'
            #!/bin/bash
            set -euo pipefail
            echo "uniffi-bindgen $*" >> "$STUB_LOG"
            out_dir=""
            while [[ $# -gt 0 ]]; do
                case "$1" in --out-dir) out_dir="$2"; shift 2 ;; *) shift 1 ;; esac
            done
            mkdir -p "$out_dir"
            printf 'public func stubFfi() {}\\n' > "$out_dir/spooky_ffi.swift"
            printf 'void stub_ffi(void);\\n' > "$out_dir/spooky_ffiFFI.h"
            printf 'module spooky_ffiFFI { header "spooky_ffiFFI.h" }\\n' > "$out_dir/spooky_ffiFFI.modulemap"
            BINDGEN
                chmod 755 target/debug/uniffi-bindgen
                exit 0
            fi
            profile_dir="debug"
            target_triple=""
            args=("$@")
            idx=0

            while [[ $idx -lt ${#args[@]} ]]; do
                case "${args[$idx]}" in
                    --release)
                        profile_dir="release"
                        idx=$((idx + 1))
                        ;;
                    --target)
                        target_triple="${args[$((idx + 1))]}"
                        idx=$((idx + 2))
                        ;;
                    *)
                        idx=$((idx + 1))
                        ;;
                esac
            done

            if [[ -n "$target_triple" ]]; then
                out_dir="target/$target_triple/$profile_dir"
            else
                out_dir="target/$profile_dir"
            fi

            mkdir -p "$out_dir"
            tag="${target_triple:-native}-$profile_dir"
            printf 'static-archive-%s\\n' "$tag" > "$out_dir/libspooky_ffi.a"
            printf '#!/bin/sh\\n# %s\\nexit 0\\n' "$tag" > "$out_dir/spooky-callback"
            chmod 755 "$out_dir/spooky-callback"
            """

        for (name, body) in [("rustc", rustcStub), ("xcrun", xcrunStub), ("cargo", cargoStub)] {
            let url = binDir.appending(path: name)
            try Data(body.utf8).write(to: url)
            try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: url.path)
        }
    }
}
