import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - GlobalGitConfig

/// 读写本机用户的全局 Git 配置，影响本机所有仓库；服务器仓库使用服务器上的配置，不受影响。
public struct GlobalGitConfig: Sendable {
    /// 执行 git 的位置；`--global` 与所在目录无关，写入经这个位置的写队列串行。
    package let runner: GitRunner

    /// 在用户主目录执行 git。
    public init(transport: TransportRuntime = TransportRuntime()) {
        runner = GitRunner(location: .local(path: NSHomeDirectory()), transport: transport)
    }

    /// 使用指定的执行器，测试以此隔离用户的配置。
    package init(runner: GitRunner) {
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
        let pairs = environment
            .sorted { $0.key < $1.key }
            .map { FfiKeyValue(key: $0.key, value: $0.value) }

        return withoutActuallyEscaping(fileExists) { escapableFileExists in
            let probe = PathExistsProbeAdapter(fileExists: escapableFileExists)

            return configGlobalFilePath(
                environment: pairs,
                defaultHome: NSHomeDirectory(),
                probe: probe
            )
        }
    }

    /// 读取各项；配置文件不存在或这些键都没有时得到全部未配置的快照。
    ///
    /// `--includes` 让读取与 Git 实际生效的值一致，`[include]` 引入的文件也算在内。
    public func read() async throws -> GlobalGitConfiguration {
        try await runner.remote?.requireBundledWrapper()

        do {
            let ffiConfig = try await withRustCancellation { token in
                try await configReadGlobal(runner: runner.ffi, cancelToken: token)
            }

            return GlobalGitConfiguration(ffiConfig: ffiConfig)
        } catch {
            throw RustErrorMapping.mapConfigurationError(error)
        }
    }

    /// 依次写入一组键；值为 nil 时删除这个键的全部值，键本来就没有不算失败。
    ///
    /// 几项在同一个写锁中写入，值经独立参数传递，以短横线开头也不会被当作选项。
    ///
    /// - Parameter entries: 键与新值。
    public func set(_ entries: [(key: String, value: String?)]) async throws {
        try await runner.remote?.requireBundledWrapper()

        let ffiEntries = entries.map { FfiConfigEntry(key: $0.key, value: $0.value) }

        do {
            try await withRustCancellation { token in
                try await configSetGlobal(
                    runner: runner.ffi,
                    entries: ffiEntries,
                    cancelToken: token
                )
            }
        } catch {
            throw RustErrorMapping.mapConfigurationError(error)
        }
    }
}

// MARK: - PathExistsProbeAdapter

/// 将宿主侧同步路径存在性检查闭包适配为 Rust `FfiPathExistsProbe` 回调接口。
private final class PathExistsProbeAdapter: FfiPathExistsProbe {
    /// 仅在同步 FFI 调用期间使用的存在性判断闭包，由 `withoutActuallyEscaping` 保证生命周期。
    private nonisolated(unsafe) let fileExists: (String) -> Bool

    /// 使用路径检查闭包初始化探针适配器。
    init(fileExists: @escaping (String) -> Bool) {
        self.fileExists = fileExists
    }

    /// 判断指定路径上的文件是否存在。
    func fileExists(path: String) -> Bool {
        fileExists(path)
    }
}
