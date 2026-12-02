import Foundation
import SpookyDomain

// MARK: - RepositorySVN

/// 本机工作区与 git-svn 的同步入口。Git 远端由原有同步服务处理。
public struct RepositorySVN: Sendable {
    /// 绑定仓库及当前 Git 设置的执行器。
    let runner: GitRunner

    /// 创建一次 SVN 查询或同步使用的服务。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 从本地仓库配置读取 SVN 远端及其主线、分支、标签映射。
    public func remotes(includingTrackedReferences: Bool = false) async throws -> [SVNRemote] {
        guard runner.location.host == nil else { return [] }

        let result = try await runner.execute(
            ["config", "-z", "--local", "--get-regexp", "^svn-remote\\..*\\.(url|fetch|branches|tags)$"],
            acceptedExitCodes: [0, 1]
        )
        let entries = try Self.configEntries(result.standardOutput)

        // 同一小节允许多条分支或标签映射，点号也可以是远端名的一部分。
        let remotes: [SVNRemote] = try Dictionary(grouping: entries, by: \.name).compactMap { name, entries in
            let urls = entries.filter { $0.key == "url" }.map(\.value)
            guard urls.count == 1, let url = SVNCommand.url(urls[0], forDisplay: true) else { return nil }

            let mappings = try entries.filter { $0.key != "url" }.map {
                guard let separator = $0.value.lastIndex(of: ":") else { throw SVNFailure.target }

                let ref = $0.value[$0.value.index(after: separator)...]
                guard ref.hasPrefix("refs/") else { throw SVNFailure.target }

                return SVNRemote.Mapping(path: String($0.value[..<separator]), reference: String(ref))
            }
            return SVNRemote(id: name, url: url, mappings: mappings)
        }
        .sorted { $0.id < $1.id }

        guard includingTrackedReferences, !remotes.isEmpty else { return remotes }
        return try await withTrackedReferences(remotes)
    }

    /// 更新所选 SVN 远端的跟踪引用。工作区可以有本地改动。
    public func fetch(_ remote: String) async throws {
        try await SVNCommand.requireAvailable(runner)
        _ = try await configuredRemote(remote)
        _ = try await SVNCommand.run(["fetch", "--no-checkout", "--", remote], using: runner, outputMode: .streamed)
    }

    /// 更新当前分支。标准 Git 变基状态供现有工作区继续或中止。
    public func update(_ remote: String) async throws {
        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)
            try await SVNCommand.requireAvailable(runner)
            _ = try await service.cleanBranch()
            _ = try await service.upstream(for: remote)

            do {
                _ = try await SVNCommand.run(["rebase", "--merge"], using: runner, outputMode: .streamed)
            } catch SVNFailure.command {
                // 变基停在冲突上时由工作区横幅接手，其余失败仍显示错误说明。
                guard try await WorkingCopyOperations(runner: runner).context(head: nil).operation == .rebase else {
                    throw SVNFailure.command
                }
            }
        }
    }

    /// 有待核对的发布时返回其远端名，供重开窗口后恢复入口。
    public func pendingRemote() async throws -> String? {
        guard runner.location.host == nil else { return nil }
        return try await pendingPublish()?.plan.remote
    }

    /// 返回 Git dry-run 选定的上游，并核对它属于用户选中的 SVN 远端。
    func upstream(for remote: String) async throws -> (reference: String, url: String) {
        let remotes = try await remotes()
        let result = try await SVNCommand.run(["rebase", "--dry-run"], using: runner)
        let lines = String(decoding: result.standardOutput, as: UTF8.self).split(separator: "\n")
        let refLine = lines.filter { $0.hasPrefix("Remote Branch: ") }
        let urlLine = lines.filter { $0.hasPrefix("SVN URL: ") }

        guard
            refLine.count == 1, urlLine.count == 1,
            let ref = refLine.first.map({ String($0.dropFirst("Remote Branch: ".count)) }),
            let rawURL = urlLine.first.map({ String($0.dropFirst("SVN URL: ".count)) }),
            let url = SVNCommand.url(rawURL, forDisplay: true),
            remotes.filter({ $0.mappings.contains { $0.contains(ref) } }).map(\.id) == [remote]
        else { throw SVNFailure.target }

        return (ref, url)
    }

    /// 确认当前是已检出的具名分支，且暂存区、工作区及进行中的操作均不阻塞同步。
    func cleanBranch() async throws -> String {
        async let status = runner.run(["status", "--porcelain=v1", "-z", "--untracked-files=all", "--ignore-submodules=none"])
        async let context = WorkingCopyOperations(runner: runner).context(head: nil)

        let (changes, progress) = try await (status, context)
        guard changes.isEmpty, progress.operation == nil else { throw SVNFailure.dirty }
        guard let branch = try await currentBranch() else { throw SVNFailure.target }

        return branch
    }

    /// 获取当前具名分支，分离 HEAD 或变基停顿时返回 nil。
    func currentBranch() async throws -> String? {
        let output = try await runner.run(["branch", "--show-current"])
        let branch = String(decoding: output, as: UTF8.self).trimmingCharacters(in: .newlines)
        return branch.isEmpty ? nil : "refs/heads/" + branch
    }

    /// 轮到命令执行时确认所选 SVN 远端仍存在。
    func configuredRemote(_ name: String) async throws -> SVNRemote {
        guard let remote = try await remotes().first(where: { $0.id == name }) else { throw SVNFailure.target }
        return remote
    }

    /// SVN 的通配映射可能覆盖 Git 远端的同一命名空间，用本机修订映射确认哪些引用由 git-svn 跟踪。
    private func withTrackedReferences(_ remotes: [SVNRemote]) async throws -> [SVNRemote] {
        let path = try await runner.run(["rev-parse", "--path-format=absolute", "--git-path", "svn"])
        let metadata = String(decoding: path, as: UTF8.self).dropLast()
        let data = try await runner.run(["for-each-ref", "--format=%(refname)", "refs/heads", "refs/remotes", "refs/tags"])
        let refs = String(decoding: data, as: UTF8.self).split(separator: "\n").map(String.init)
        let candidates = refs.filter { ref in remotes.contains { $0.mappings.contains { $0.contains(ref) } } }
        let paths = Dictionary(uniqueKeysWithValues: candidates.map { (String(metadata) + "/" + $0, $0) })
        let existing = RepositoryFiles(runner: runner).existingLocalDirectories(Array(paths.keys))
        let tracked = existing.compactMap { paths[$0] }

        return remotes.map { remote in
            SVNRemote(
                id: remote.id,
                url: remote.url,
                mappings: remote.mappings,
                trackedReferences: Set(tracked.filter { ref in remote.mappings.contains { $0.contains(ref) } })
            )
        }
    }

}

// MARK: - Helpers

extension RepositorySVN {
    /// 按 Git 的 NUL 记录及首个换行符切开配置，保留路径里的空格和额外换行。
    static func configEntries(_ data: Data) throws -> [(name: String, key: String, value: String)] {
        try data.split(separator: 0).map { entry in
            guard
                let text = String(bytes: entry, encoding: .utf8),
                let newline = text.firstIndex(of: "\n"),
                let dot = text[..<newline].lastIndex(of: "."),
                text.hasPrefix("svn-remote."),
                dot > text.index(text.startIndex, offsetBy: "svn-remote.".count)
            else { throw SVNFailure.target }

            let name = text.dropFirst("svn-remote.".count)[..<dot]
            let key = text[text.index(after: dot) ..< newline]
            let value = text[text.index(after: newline)...]
            return (String(name), String(key), String(value))
        }
    }
}
