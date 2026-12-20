import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - Commit & Identity

extension WorkingCopyOperations {
    /// 读取提交配置与钩子；钩子路径经 `rev-parse --git-path` 解析，已包含 `core.hooksPath`。
    public func commitConfiguration() async throws -> CommitConfiguration {
        let ffiConfig = try await withWorkingCopyFFI { token in
            try await workingCopyCommitConfiguration(
                runner: runner.ffi,
                cancelToken: token
            )
        }

        return CommitConfiguration(ffi: ffiConfig)
    }

    /// 选用身份档案：改写当前仓库本地配置的提交人身份，档案带签名密钥时同时写入密钥与对应的签名格式。
    public func applyIdentity(name: String, email: String, signingKey: String?) async throws {
        try await withWorkingCopyFFI { token in
            try await workingCopyApplyIdentity(
                runner: runner.ffi,
                name: name,
                email: email,
                signingKey: signingKey,
                cancelToken: token
            )
        }
    }

    /// 把身份写进仓库所在机器上当前用户的全局 Git 配置；没有自己身份的仓库都用它提交。
    public func applyGlobalIdentity(name: String, email: String) async throws {
        try await withWorkingCopyFFI { token in
            try await workingCopyApplyGlobalIdentity(
                runner: runner.ffi,
                name: name,
                email: email,
                cancelToken: token
            )
        }
    }

    /// 删除仓库本地配置里的提交人姓名与邮箱，此后提交改用全局或系统配置的身份；签名配置不变。
    public func clearIdentity() async throws {
        try await withWorkingCopyFFI { token in
            try await workingCopyClearIdentity(
                runner: runner.ffi,
                cancelToken: token
            )
        }
    }
}
