import Foundation
import Testing

@testable import SpookyMacAdapters

// MARK: - GlobalGitConfigTests

/// Settings → Git Config 的 Rust 桥接、路径探针回调与 `GitError` 错误映射。
struct GlobalGitConfigTests {
    /// 核对 `GlobalGitConfiguration.parse` 的领域映射与 `RepositoryReadError.malformedOutput` 错误映射、
    /// `GlobalGitConfig.filePath` 探针回调桥接，以及隔离 HOME 下的 `read()` / `set(_:)` 往返与 `GitError` 映射。
    @Test("全局配置解析映射、路径探针回调与隔离读写往返")
    func bridgeAndErrorMapping() async throws {
        // 领域快照与畸形输出错误映射
        let output = Data("user.name\n新 名字\0gpg.format\nssh\0commit.gpgsign\0".utf8)
        let parsed = try GlobalGitConfiguration.parse(output)

        #expect(parsed.userName == "新 名字")
        #expect(parsed.signingFormat == SigningFormat.ssh)
        #expect(parsed.signsCommits)

        // `gpg.openpgp.program` 与 `gpg.program` 按出现顺序末项覆盖，与真实 Git 一致。
        let onlyOpenPGP = try GlobalGitConfiguration.parse(Data("gpg.openpgp.program\n/opt/openpgp/gpg\0".utf8))
        #expect(onlyOpenPGP.gpgProgram == nil)
        #expect(onlyOpenPGP.gpgOpenpgpProgram == "/opt/openpgp/gpg")
        #expect(onlyOpenPGP.effectiveGPGProgram == "/opt/openpgp/gpg")

        let legacyLast = try GlobalGitConfiguration.parse(
            Data("gpg.openpgp.program\n/opt/openpgp/gpg\0gpg.program\n/opt/legacy/gpg\0".utf8)
        )
        #expect(legacyLast.effectiveGPGProgram == "/opt/legacy/gpg")

        let openPGPLast = try GlobalGitConfiguration.parse(
            Data("gpg.program\n/opt/legacy/gpg\0gpg.openpgp.program\n/opt/openpgp/gpg\0".utf8)
        )
        #expect(openPGPLast.effectiveGPGProgram == "/opt/openpgp/gpg")

        // 纯空白与同键后置空值不得复活 `effectiveGPGProgram` 或对应配置字段。
        let whitespaceOnly = try GlobalGitConfiguration.parse(Data("gpg.program\n   \0".utf8))
        #expect(whitespaceOnly.gpgProgram == nil)
        #expect(whitespaceOnly.effectiveGPGProgram == nil)

        let clearedSameKey = try GlobalGitConfiguration.parse(
            Data("gpg.program\n/opt/legacy/gpg\0gpg.program\n\0".utf8)
        )
        #expect(clearedSameKey.gpgProgram == nil)
        #expect(clearedSameKey.effectiveGPGProgram == nil)

        #expect(throws: RepositoryReadError.malformedOutput("global config")) {
            try GlobalGitConfiguration.parse(Data("user.name\nTruncated".utf8))
        }

        // Swift 存在性探针回调经 FFI 往返
        let home = ["HOME": "/Users/test"]
        let xdg = "/Users/test/.config/git/config"

        #expect(GlobalGitConfig.filePath(environment: home, fileExists: { $0 == xdg }) == xdg)

        let overridden = home.merging(["GIT_CONFIG_GLOBAL": "/tmp/指定 文件"]) { $1 }

        #expect(GlobalGitConfig.filePath(environment: overridden, fileExists: { _ in false }) == "/tmp/指定 文件")

        // 隔离 HOME 下读写往返与无效配置的 GitError 映射
        let isolated = try IsolatedHome()
        defer { isolated.remove() }

        let config = GlobalGitConfig(runner: isolated.runner)

        try await config.set([
            (GlobalGitConfiguration.Key.userName, "-名字 带空格"),
            (GlobalGitConfiguration.Key.signingFormat, "ssh"),
        ])

        let read = try await config.read()

        #expect(read.userName == "-名字 带空格")
        #expect(read.signingFormat == SigningFormat.ssh)

        try await config.set([(GlobalGitConfiguration.Key.signingFormat, nil)])
        #expect(try await config.read().signingFormat == nil)

        try "[user\n name = x\n".write(
            to: isolated.directory.appending(path: ".gitconfig"),
            atomically: true,
            encoding: .utf8
        )

        let invalid = await #expect(throws: GitError.self) {
            try await config.read()
        }

        #expect(invalid?.exitCode == 128)
    }
}

// MARK: - IsolatedHome

/// 独占的临时 HOME：`--global` 读写其中的 `.gitconfig`，不碰用户真实的配置。
private struct IsolatedHome {
    /// 临时 HOME 目录。
    let directory: URL

    /// 以临时目录为 HOME、忽略系统配置的执行器。
    var runner: GitRunner {
        GitRunner(
            location: .local(path: directory.path),
            environment: .inherit.updating([
                "HOME": directory.path,
                "GIT_CONFIG_GLOBAL": nil,
                "XDG_CONFIG_HOME": nil,
                "GIT_CONFIG_SYSTEM": "/dev/null",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_PARAMETERS": nil,
                "GIT_CONFIG_COUNT": nil,
            ])
        )
    }

    /// 新建临时目录，路径里带空格与中文。
    init() throws {
        directory = FileManager.default.temporaryDirectory.appending(path: "Spooky-HOME-\(UUID().uuidString) 主目录")
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    }

    /// 删除临时目录。
    func remove() {
        try? FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: directory.path)
        try? FileManager.default.removeItem(at: directory)
    }
}
