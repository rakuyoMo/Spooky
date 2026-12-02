import Foundation
import SpookyDomain

// MARK: - Commit Signatures

extension RepositoryHistory {
    /// 校验一组提交的签名；校验结果随密钥环与 allowed signers 变化，不按哈希复用。
    ///
    /// SSH 签名在没有配置 allowed signers 时，Git 报告为没有签名；提交对象带签名头时改为无法校验。
    public func signatures(of commits: [String]) async throws -> [String: CommitSignature] {
        guard commits.allSatisfy(GitObjectID.isValid) else {
            throw RepositoryReadError.invalidQuery
        }

        guard !commits.isEmpty else {
            return [:]
        }

        let input = Data((commits.joined(separator: "\n") + "\n").utf8)

        // 只列出给定的提交，不沿历史展开
        let output = try await SignatureVerification.run(on: runner) { options in
            try await runner.run(
                options + Self.logOptions + [
                    "log", "--no-walk=unsorted", "--no-color", "--no-patch", "-z", CommitSignature.format,
                    "--stdin", "--",
                ],
                input: input
            )
        }

        var signatures = try CommitSignature.parse(output)
        let unsigned = commits.filter { signatures[$0]?.status == SignatureStatus.unsigned }

        for commit in try await signedObjects(unsigned) {
            signatures[commit] = CommitSignature(status: .cannotCheck)
        }

        return signatures
    }

    /// 对象里带 `gpgsig` 或 `gpgsig-sha256` 头的提交；提交对象只由哈希决定，按哈希复用。
    private func signedObjects(_ commits: [String]) async throws -> [String] {
        guard !commits.isEmpty else {
            return []
        }

        let output = try await runner.immutableRun(
            ["cat-file", "--batch"],
            input: Data((commits.joined(separator: "\n") + "\n").utf8)
        )

        return try CommitObjects.parse(output)
            .filter { CommitObjects.hasSignature($0.content) }
            .map(\.id)
    }
}
