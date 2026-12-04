import Foundation
import SpookyDomain

/// git-svn 输出与认证的本机执行边界。
enum SVNCommand {
    /// 探测所选 Git；命令本身缺失和 Perl / SVN 绑定缺失用同一恢复说明。
    static func requireAvailable(_ runner: GitRunner) async throws {
        do {
            _ = try await run(["--version"], using: runner)
        } catch is CancellationError {
            throw CancellationError()
        } catch {
            throw SVNFailure.unavailable
        }
    }

    /// 内部只读解析所需的 stdout。错误和界面进度只带结构化数据，避免泄露 SVN 环境中的凭据。
    static func run(
        _ arguments: [String],
        using runner: GitRunner,
        outputMode: OutputMode = .buffered,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws -> GitCommandResult {
        guard runner.location.host == nil else { throw SVNFailure.target }

        do {
            // git-svn 经 SVN 库自行读认证缓存，本机子进程没有终端也没有交互输入。
            return try await runner.allowingInteraction(false).execute(
                ["-c", "core.editor=:", "-c", "rebase.autoStash=false", "-c", "rebase.updateRefs=false", "svn"]
                    + arguments,
                outputMode: outputMode,
                onOutput: onOutput
            )
        } catch let error as GitError {
            if error.isCancelled { throw CancellationError() }

            let message = String(decoding: error.result.standardError, as: UTF8.self).lowercased()
            if ["certificate", "e230001", "e170001: server ssl"].contains(where: message.contains) {
                throw SVNFailure.certificate
            }

            if
                ["authenticat", "authoriz", "e170001", "e215004", "credentials", "password", "forbidden"]
                    .contains(where: message.contains)
            {
                throw SVNFailure.authentication
            }

            throw SVNFailure.command
        }
    }

    /// 接受 SVN 库可用的地址，认证由客户端环境提供。展示时仅保留无用户信息的地址。
    static func url(_ value: String, forDisplay: Bool = false) -> String? {
        guard
            !value.contains(where: \.isWhitespace),
            var parts = URLComponents(string: value),
            let scheme = parts.scheme?.lowercased(),
            ["file", "http", "https", "svn", "svn+ssh"].contains(scheme),
            forDisplay || parts.password == nil,
            parts.query == nil,
            parts.fragment == nil
        else { return nil }

        if scheme == "file" {
            guard parts.path.hasPrefix("/") else { return nil }
            if parts.host == nil { parts.host = "" }
        } else {
            guard let host = parts.host, !host.isEmpty else { return nil }
        }

        if forDisplay {
            parts.user = nil
            parts.password = nil
        }
        parts.scheme = scheme
        parts.host = parts.host?.lowercased()

        // git-svn 在探测时会移除末尾斜杠。保留百分号编码，避免把路径里的分隔符当作目录边界。
        while parts.percentEncodedPath.count > 1, parts.percentEncodedPath.hasSuffix("/") {
            parts.percentEncodedPath.removeLast()
        }

        return parts.string
    }
}
