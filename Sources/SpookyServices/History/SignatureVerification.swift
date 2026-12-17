import SpookyCoreBindings
import SpookyDomain

// MARK: - SignatureVerification

/// 经 Rust 核心统一校验附注标签与提交签名，确保本机与远端均使用无网络的 gpg 包装器。
package enum SignatureVerification {
    /// 校验单个附注标签的签名；轻量标签与没有签名的附注标签都记为没有签名。
    ///
    /// - Parameters:
    ///   - reference: 完整引用名，如 `refs/tags/v1.0`。
    ///   - runner: 所在仓库的执行器。
    package static func verifyTag(_ reference: String, on runner: GitRunner) async throws -> CommitSignature {
        let signature = try await runner.withHistoryFFI { ffiRunner, token in
            try await historyVerifyTagSignature(
                runner: ffiRunner,
                reference: reference,
                cancelToken: token
            )
        }

        return CommitSignature(ffi: signature)
    }
}
