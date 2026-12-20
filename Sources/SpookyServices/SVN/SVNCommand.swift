import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - SVNCommand

/// git-svn 输出与认证的本机执行边界。
package enum SVNCommand {
    /// 探测所选 Git；命令本身缺失和 Perl / SVN 绑定缺失用同一恢复说明。
    package static func requireAvailable(_ runner: GitRunner) async throws {
        try await runner.remote?.requireBundledWrapper()
        let ffiRunner = runner.ffi

        do {
            try await withRustCancellation { token in
                try await svnRequireAvailable(runner: ffiRunner, cancelToken: token)
            }
        } catch {
            throw RustErrorMapping.mapSvnFailure(error)
        }
    }

    /// 内部只读解析所需的 stdout。错误和界面进度只带结构化数据，避免泄露 SVN 环境中的凭据。
    package static func run(
        _ arguments: [String],
        using runner: GitRunner,
        outputMode: OutputMode = .buffered,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws -> GitCommandResult {
        try await runner.remote?.requireBundledWrapper()
        let ffiRunner = runner.ffi
        let ffiMode: FfiOutputMode = outputMode == .streamed ? .streamed : .buffered
        let sink = onOutput.map { GitOperationSinkAdapter(event: { _ in }, onOutput: $0) }

        do {
            let result = try await withRustCancellation { token in
                try await svnRun(
                    runner: ffiRunner,
                    arguments: arguments,
                    outputMode: ffiMode,
                    sink: sink,
                    cancelToken: token
                )
            }

            return GitCommandResult(ffiResult: result)
        } catch {
            throw RustErrorMapping.mapSvnFailure(error)
        }
    }

    /// 接受 SVN 库可用的地址，认证由客户端环境提供。展示时仅保留无用户信息的地址。
    package static func url(_ value: String, forDisplay: Bool = false) -> String? {
        // swiftformat:disable:next acronyms
        svnNormalizeUrl(value: value, forDisplay: forDisplay)
    }
}
