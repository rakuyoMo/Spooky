import Foundation
import SpookyDomain

// MARK: - Recovery

extension RemoteConnection {
    /// 重连后的核对由 Git 定位元数据，只检查锁与进行中操作的存在性。
    func reconcile() async throws -> RemoteRecoverySnapshot {
        let rawStatus = try await runWrapped(
            ["status", "--porcelain=v2", "-z", "--branch", "--untracked-files=normal"],
            input: nil,
            acceptedExitCodes: [0],
            allowsInteraction: false,
            writing: false,
            onOutput: { _ in }
        )
        let names = ["index.lock", "MERGE_HEAD", "rebase-merge", "rebase-apply"]
        var paths: [String] = []

        for name in names {
            let result = try await runWrapped(
                ["rev-parse", "--path-format=absolute", "--git-path", name],
                input: nil,
                acceptedExitCodes: [0],
                allowsInteraction: false,
                writing: false,
                onOutput: { _ in }
            )
            paths.append(String(decoding: result.standardOutput.dropLast(), as: UTF8.self))
        }

        // 获取与推送中断时，远端跟踪分支是否已被改动要另行核对
        let references = try await runWrapped(
            ["for-each-ref", "--format=%(refname)%00%(objectname)", "refs/remotes"],
            input: nil,
            acceptedExitCodes: [0],
            allowsInteraction: false,
            writing: false,
            onOutput: { _ in }
        )

        let flags = try await inspectFlags(paths)
        let snapshot = RemoteRecoverySnapshot(
            status: try WorkingCopyStatus(porcelainV2: rawStatus.standardOutput),
            indexLocked: flags[0],
            merging: flags[1],
            rebasing: flags[2] || flags[3],
            checkedAt: Date(),
            remoteReferences: try RemoteRecoverySnapshot.parseReferences(references.standardOutput)
        )
        requiresReconciliation = false
        return snapshot
    }
}
