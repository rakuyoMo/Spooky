import Foundation
import Observation
import SpookyMacAdapters
import SpookyServices

// MARK: - CommitSignatureStore

/// 一个仓库窗口里校验过的提交签名：薄 `@Observable` 桥接至无头 ``HeadlessCommitSignatureEngine``。
///
/// 校验结果随密钥环与 allowed signers 变化，只在本窗口里保留，切换仓库或改变校验开关时清空。
@MainActor
@Observable
final class CommitSignatureStore {
    /// 列表开启签名校验的偏好键。
    static let verifiesKey = "historyVerifySignatures"

    /// 已校验的提交签名，键是提交的完整哈希。
    private(set) var signatures: [String: CommitSignature] = [:]

    /// 当前是否绑定了可执行签名校验的仓库。
    private(set) var canVerify = false

    /// 底层无头提交签名状态机。
    @ObservationIgnored
    private let core: HeadlessCommitSignatureEngine

    /// 当前绑定的仓库命令执行器（生产路径直走 Rust 验签）。
    @ObservationIgnored
    private var runner: GitRunner? = nil

    /// 批量校验提交签名的自定义委托（测试或外部注入兼容路径）。
    @ObservationIgnored
    private var commitVerifier: (@Sendable ([String]) async throws -> [String: CommitSignature])? = nil

    /// 校验标签签名的自定义委托（测试或外部注入兼容路径）。
    @ObservationIgnored
    private var tagVerifier: (@Sendable (String) async throws -> CommitSignature)? = nil

    /// 正在合并请求的任务。
    @ObservationIgnored
    private var batch: Task<Void, Never>? = nil

    /// 创建提交签名存储；会话场景注入句柄共享的无头签名引擎。
    init(core: HeadlessCommitSignatureEngine = HeadlessCommitSignatureEngine()) {
        self.core = core
        canVerify = core.canVerify
        signatures = core.signatures
    }

    /// 绑定当前仓库执行器；关闭或切换仓库时传入 `nil`。
    func bind(runner: GitRunner?) {
        self.runner = runner
        commitVerifier = nil
        tagVerifier = nil
        core.setCanVerify(runner != nil)
        canVerify = core.canVerify
    }

    /// 绑定当前仓库的自定义签名校验器；关闭或切换仓库时传入 `nil`。
    func bind(
        commitVerifier: (@Sendable ([String]) async throws -> [String: CommitSignature])?,
        tagVerifier: (@Sendable (String) async throws -> CommitSignature)?
    ) {
        runner = nil
        self.commitVerifier = commitVerifier
        self.tagVerifier = tagVerifier
        core.setCanVerify(commitVerifier != nil)
        canVerify = core.canVerify
    }

    /// 请求校验一个提交；没有绑定仓库、已有结果或已在查询中时不重复请求。
    func request(_ commit: String) {
        guard core.request(commit) else {
            return
        }

        batch = Task { [weak self] in
            // 让同一轮布局里的其它行先登记，再一起查询。
            await Task.yield()

            guard let self, !Task.isCancelled else {
                return
            }

            batch = nil
            await flushPendingBatch()
        }
    }

    /// 校验一个标签的签名；没有绑定仓库时返回 `nil`，校验失败按无法校验返回。
    func verifyTag(_ reference: String) async -> CommitSignature? {
        if let runner {
            do {
                try await runner.remote?.requireBundledWrapper()
                let ffiRunner = runner.ffi

                return try await withRustCancellation { token in
                    await self.core.verifyTag(
                        runner: ffiRunner,
                        reference: reference,
                        cancelToken: token
                    )
                }
            } catch {
                guard !Task.isCancelled else {
                    return nil
                }

                return CommitSignature(status: .cannotCheck)
            }
        }

        guard let tagVerifier else {
            return nil
        }

        let result = try? await tagVerifier(reference)

        guard !Task.isCancelled else {
            return nil
        }

        return result ?? CommitSignature(status: .cannotCheck)
    }

    /// 清空全部结果与进行中的请求。
    func reset() {
        batch?.cancel()
        batch = nil
        core.reset()
        signatures = [:]
    }

    /// 执行合并后的一批提交签名校验并同步写回镜像字典。
    private func flushPendingBatch() async {
        guard let pending = core.takePendingBatch() else {
            return
        }

        if let runner {
            do {
                try await runner.remote?.requireBundledWrapper()
                let ffiRunner = runner.ffi

                let result = try await withRustCancellation { token in
                    await self.core.prepareBatchVerify(
                        runner: ffiRunner,
                        commits: pending.commits,
                        cancelToken: token
                    )
                }

                guard !Task.isCancelled else {
                    _ = core.applyBatchResult(
                        generation: pending.generation,
                        commits: pending.commits,
                        signatures: nil
                    )
                    return
                }

                if
                    core.applyBatchResult(
                        generation: pending.generation,
                        commits: pending.commits,
                        signatures: result
                    )
                {
                    signatures = core.signatures
                }
            } catch {
                _ = core.applyBatchResult(
                    generation: pending.generation,
                    commits: pending.commits,
                    signatures: nil
                )
            }

            return
        }

        guard let commitVerifier else {
            return
        }

        do {
            let result = try await commitVerifier(pending.commits)

            guard !Task.isCancelled else {
                _ = core.applyBatchResult(
                    generation: pending.generation,
                    commits: pending.commits,
                    signatures: nil
                )
                return
            }

            if
                core.applyBatchResult(
                    generation: pending.generation,
                    commits: pending.commits,
                    signatures: result
                )
            {
                signatures = core.signatures
            }
        } catch {
            // 校验失败（如断线）时允许之后重新请求，界面不显示签名。
            _ = core.applyBatchResult(
                generation: pending.generation,
                commits: pending.commits,
                signatures: nil
            )
        }
    }
}
