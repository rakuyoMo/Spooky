import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - HeadlessRepositoryCommandPlan

/// 仓库命令远程传输规划输入，对应 Rust ``FfiRepositoryCommandPlan``。
public enum HeadlessRepositoryCommandPlan: Sendable, Equatable, Hashable {
    /// 获取远端更新。
    case fetch(remote: String?)

    /// 拉取远端分支。
    case pull(remote: String?, branch: String?)

    /// 推送本地分支。
    case push(remote: String, branch: String, destination: String)

    /// 发布本地分支。
    case publishBranch(remote: String, branch: String, destination: String)

    /// 推送指定版本。
    case pushRevision(remote: String)

    /// 发布单个标签。
    case publishTag(remote: String)

    /// 删除本地标签，可选同步删除远端标签。
    case deleteTags(remote: String?)

    /// 重命名远端分支。
    case renameRemoteBranch(remote: String)

    /// Git SVN 远端同步操作（获取、更新、核对或发布）。
    case svn(remote: String, transfer: ActivityTransfer, touchesWorkingCopy: Bool)

    /// 仅在本地执行。
    case localOnly(touchesWorkingCopy: Bool)

    /// 转换为 Rust FFI 规划输入枚举。
    package var ffiValue: FfiRepositoryCommandPlan {
        switch self {
        case .fetch(let remote):
            .fetch(remote: remote)

        case .pull(let remote, let branch):
            .pull(remote: remote, branch: branch)

        case .push(let remote, let branch, let destination):
            .push(remote: remote, branch: branch, destination: destination)

        case .publishBranch(let remote, let branch, let destination):
            .publishBranch(remote: remote, branch: branch, destination: destination)

        case .pushRevision(let remote):
            .pushRevision(remote: remote)

        case .publishTag(let remote):
            .publishTag(remote: remote)

        case .deleteTags(let remote):
            .deleteTags(remote: remote)

        case .renameRemoteBranch(let remote):
            .renameRemoteBranch(remote: remote)

        case .svn(let remote, let transfer, let touchesWorkingCopy):
            .svn(
                remote: remote,
                transfer: EngineFFI.toFFI(transfer),
                touchesWorkingCopy: touchesWorkingCopy
            )

        case .localOnly(let touchesWorkingCopy):
            .localOnly(touchesWorkingCopy: touchesWorkingCopy)
        }
    }
}

// MARK: - HeadlessRepositoryCommandExecutionMeta

/// 仓库命令执行规划的派生元数据，对应 Rust ``FfiRepositoryCommandExecutionMeta``。
public struct HeadlessRepositoryCommandExecutionMeta: Sendable, Equatable, Hashable {
    /// 关联的远程传输活动目标（纯本地操作时为 `nil`）。
    public let activityTarget: ActivityTarget?

    /// 是否会修改工作区文件或暂存区索引。
    public let touchesWorkingCopy: Bool

    /// 从 Rust FFI 元数据构造。
    package init(ffi: FfiRepositoryCommandExecutionMeta) {
        activityTarget = ffi.activityTarget.map(EngineFFI.fromFFI)
        touchesWorkingCopy = ffi.touchesWorkingCopy
    }
}

// MARK: - HeadlessCommandPlan

/// 仓库命令活动目标与工作区触碰元数据的薄桥接入口，转发至 Rust ``ffiCommandPlan*``。
public enum HeadlessCommandPlan {
    /// 推算指定命令规划对应的远程传输活动目标。
    public static func activityTarget(for plan: HeadlessRepositoryCommandPlan) -> ActivityTarget? {
        ffiCommandPlanActivityTarget(plan: plan.ffiValue).map(EngineFFI.fromFFI)
    }

    /// 推算指定命令规划的活动目标与工作区触碰标记。
    public static func executionMeta(
        for plan: HeadlessRepositoryCommandPlan
    ) -> HeadlessRepositoryCommandExecutionMeta {
        HeadlessRepositoryCommandExecutionMeta(
            ffi: ffiCommandPlanExecutionMeta(plan: plan.ffiValue)
        )
    }
}
