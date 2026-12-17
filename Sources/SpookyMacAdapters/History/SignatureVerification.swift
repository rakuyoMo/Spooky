import SpookyDomain
import SpookyServices

// MARK: - Tag Signatures

extension RepositoryReferences {
    /// 校验标签的签名；轻量标签与没有签名的附注标签都记为没有签名。
    ///
    /// - Parameter reference: 完整引用名，如 `refs/tags/v1.0`。
    public func signature(ofTag reference: String) async throws -> CommitSignature {
        try await SignatureVerification.verifyTag(reference, on: runner)
    }
}
