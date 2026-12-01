import Foundation
import SpookyDomain

// MARK: - GlobalGitConfig

/// 读写本机用户的全局 Git 配置，影响本机所有仓库；服务器仓库使用服务器上的配置，不受影响。
public struct GlobalGitConfig: Sendable {
    /// 执行 git 的位置；`--global` 与所在目录无关，写入经这个位置的写队列串行。
    let runner: GitRunner

    /// 在用户主目录执行 git。
    public init(transport: TransportRuntime = TransportRuntime()) {
        runner = GitRunner(location: .local(path: NSHomeDirectory()), transport: transport)
    }

    /// 使用指定的执行器，测试以此隔离用户的配置。
    init(runner: GitRunner) {
        self.runner = runner
    }

    /// 全局配置文件的路径，与 Git 写入 `--global` 时的选择一致。
    ///
    /// `GIT_CONFIG_GLOBAL` 优先；否则 `~/.gitconfig` 存在或 XDG 的 `git/config` 不存在时是 `~/.gitconfig`，
    /// 只有 XDG 的文件存在时是它。
    ///
    /// - Parameters:
    ///   - environment: 进程环境。
    ///   - fileExists: 判断文件是否存在。
    public static func filePath(
        environment: [String: String] = ProcessInfo.processInfo.environment,
        fileExists: (String) -> Bool = { FileManager.default.fileExists(atPath: $0) }
    ) -> String {
        if let path = environment["GIT_CONFIG_GLOBAL"], !path.isEmpty {
            return path
        }

        let home = environment["HOME"].flatMap { $0.isEmpty ? nil : $0 } ?? NSHomeDirectory()
        let legacy = URL(fileURLWithPath: home).appending(path: ".gitconfig").path

        let xdgBase = environment["XDG_CONFIG_HOME"].flatMap { $0.isEmpty ? nil : $0 }
            ?? URL(fileURLWithPath: home).appending(path: ".config").path
        let xdg = URL(fileURLWithPath: xdgBase).appending(path: "git/config").path

        return !fileExists(legacy) && fileExists(xdg) ? xdg : legacy
    }

    /// 读取各项；配置文件不存在或这些键都没有时得到全部未配置的快照。
    ///
    /// `--includes` 让读取与 Git 实际生效的值一致，`[include]` 引入的文件也算在内。
    public func read() async throws -> GlobalGitConfiguration {
        let result = try await runner.execute(
            ["config", "--global", "--includes", "-z", "--get-regexp", GlobalGitConfiguration.pattern],
            acceptedExitCodes: [0, 1]
        )

        return try GlobalGitConfiguration.parse(result.standardOutput)
    }

    /// 依次写入一组键；值为 nil 时删除这个键的全部值，键本来就没有不算失败。
    ///
    /// 几项在同一个写锁中写入，值经独立参数传递，以短横线开头也不会被当作选项。
    ///
    /// - Parameter entries: 键与新值。
    public func set(_ entries: [(key: String, value: String?)]) async throws {
        try await runner.writeTransaction { runner in
            for (key, value) in entries {
                if let value {
                    _ = try await runner.run(["config", "--global", "--replace-all", "--", key, value])
                } else {
                    _ = try await runner.execute(
                        ["config", "--global", "--unset-all", "--", key],
                        acceptedExitCodes: [0, 5]
                    )
                }
            }
        }
    }
}
