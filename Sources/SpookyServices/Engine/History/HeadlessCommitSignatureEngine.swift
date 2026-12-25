import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessSignatureBatch

/// 一轮待执行的提交签名校验批次。
public struct HeadlessSignatureBatch: Sendable, Equatable {
    /// 取出批次时的状态机代次。
    public let generation: UInt64

    /// 待校验的提交完整哈希列表。
    public let commits: [String]
}

// MARK: - HeadlessCommitSignatureEngine

/// 提交与标签签名校验无头状态机：薄桥接至 Rust ``FfiCommitSignatureEngine``。
@MainActor
public final class HeadlessCommitSignatureEngine {
    /// 底层 Rust 签名引擎。
    package let ffi: FfiCommitSignatureEngine

    /// 当前是否已绑定可执行签名校验的仓库。
    public var canVerify: Bool {
        ffi.canVerify()
    }

    /// 当前已校验的提交签名映射。
    public var signatures: [String: CommitSignature] {
        ffi.signatures().mapValues(CommitSignature.init(ffi:))
    }

    /// 创建独立的签名校验引擎。
    public init() {
        ffi = FfiCommitSignatureEngine()
    }

    /// 使用既有 Rust 签名引擎构造无头封装。
    package init(ffi: FfiCommitSignatureEngine) {
        self.ffi = ffi
    }

    /// 设置当前是否已绑定可执行签名校验的仓库。
    public func setCanVerify(_ canVerify: Bool) {
        ffi.setCanVerify(canVerify: canVerify)
    }

    /// 登记一个提交签名校验请求；仅当需要新起一轮合并刷新时返回 `true`。
    public func request(_ commitID: String) -> Bool {
        // swiftformat:disable:next acronyms
        ffi.request(commitId: commitID)
    }

    /// 原子取出待批量校验的提交队列，供自定义闭包委托复用同一状态机。
    public func takePendingBatch() -> HeadlessSignatureBatch? {
        ffi.takePendingBatch().map {
            HeadlessSignatureBatch(generation: $0.generation, commits: $0.commits)
        }
    }

    /// 回填自定义闭包批量校验结果。
    public func applyBatchResult(
        generation: UInt64,
        commits: [String],
        signatures: [String: CommitSignature]?
    ) -> Bool {
        let ffiSignatures = signatures?.mapValues(\.ffiValue)

        return ffi.applyBatchResult(
            generation: generation,
            commits: commits,
            signatures: ffiSignatures
        )
    }

    /// 在后台线程批量校验指定提交列表签名，不持锁修改状态机。
    package func prepareBatchVerify(
        runner: FfiGitRunner,
        commits: [String],
        cancelToken: FfiCancelToken = FfiCancelToken()
    ) async -> [String: CommitSignature]? {
        let result = await ffi.prepareBatchVerify(
            runner: runner,
            commits: commits,
            cancelToken: cancelToken
        )

        return result?.mapValues(CommitSignature.init(ffi:))
    }

    /// 经 Rust `GitRunner` 刷新待校验队列并返回本批次新得到的签名映射。
    package func flushPending(
        runner: FfiGitRunner,
        cancelToken: FfiCancelToken = FfiCancelToken()
    ) async -> [String: CommitSignature]? {
        let result = await ffi.flushPending(runner: runner, cancelToken: cancelToken)
        return result?.mapValues(CommitSignature.init(ffi:))
    }

    /// 校验单个附注标签签名。
    package func verifyTag(
        runner: FfiGitRunner,
        reference: String,
        cancelToken: FfiCancelToken = FfiCancelToken()
    ) async -> CommitSignature? {
        await ffi.verifyTag(runner: runner, reference: reference, cancelToken: cancelToken)
            .map(CommitSignature.init(ffi:))
    }

    /// 递增代次并清空全部签名与待校验队列。
    public func reset() {
        ffi.reset()
    }
}

// MARK: - CommitSignature + FFI

extension CommitSignature {
    /// 转换为 Rust FFI 提交签名结构。
    package var ffiValue: FfiCommitSignature {
        FfiCommitSignature(
            status: status.ffiValue,
            signer: signer,
            key: key,
            primaryFingerprint: primaryFingerprint,
            fingerprint: fingerprint
        )
    }
}

extension SignatureStatus {
    /// 转换为 Rust FFI 签名状态枚举。
    package var ffiValue: FfiSignatureStatus {
        switch self {
        case .good: .good
        case .bad: .bad
        case .unknownValidity: .unknownValidity
        case .expiredSignature: .expired
        case .expiredKey: .expiredKey
        case .revokedKey: .revokedKey
        case .cannotCheck: .cannotCheck
        case .unsigned: .unsigned
        }
    }
}
