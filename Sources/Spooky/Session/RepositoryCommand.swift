import Foundation
import SpookyMacAdapters
import SpookyServices

// MARK: - RepositoryCommand

/// 界面向仓库会话提交的结构化写操作命令。
enum RepositoryCommand: Sendable {
    /// 新建或跟踪分支。
    case createBranch(BranchCreation)

    /// 获取远端更新。
    case fetch(Fetch)

    /// 从指定 SVN 远端获取、更新或核对，发布须携带确认过的范围。
    case svn(SVNOperation, remote: String, plan: SVNPublishPlan? = nil)

    /// 拉取远端更新。
    case pull(Pull)

    /// 推送本地分支。
    case push(Push)

    /// 发布本地分支。
    case publishBranch(PublishBranch)

    /// 合并版本。
    case merge(Merge)

    /// 将当前分支变基到指定引用。
    case rebase(onto: String, skipHooks: Bool)

    /// 将指定版本推送到远端目标引用。
    case pushRevision(revision: String, remote: String, destination: String, skipHooks: Bool)

    /// 新建标签。
    case createTag(name: String, revision: String, message: String, sign: Bool, signingKey: String?)

    /// 将单个标签推送到远端。
    case publishTag(name: String, remote: String, skipHooks: Bool)

    /// 删除本地标签，并按需同步删除远端标签。
    case deleteTags(names: [String], remote: String?)

    /// 重命名本地分支。
    case renameLocalBranch(referenceID: String, to: String)

    /// 重命名远端分支。
    case renameRemoteBranch(branch: String, on: String, to: String)

    /// 重命名远端配置。
    case renameRemote(remote: String, to: String)

    /// 批量删除远端分支。
    case deleteRemoteBranches(items: [RepositoryReference])

    /// 批量移除远端配置。
    case removeRemotes(names: [String])

    /// 为远端追加一条 refspec。
    case addRemoteRefspec(value: String, remote: String, push: Bool)

    /// 替换远端已有的 refspec。
    case replaceRemoteRefspec(original: String, value: String, remote: String, push: Bool)

    /// 修改远端的 fetch 或 push 地址。
    case setRemoteURL(value: String, remote: String, push: Bool)

    /// 修改 `.git/description` 中的仓库描述。
    case setRepositoryDescription(String)

    /// 应用仓库本地的提交人姓名与邮箱。
    case applyIdentity(name: String, email: String)

    /// 写入或清除一项仓库本地配置。
    case setLocalConfig(key: String, value: String?)

    /// 设置或清除仓库本地签名密钥，并同步写入签名格式。
    case setSigningKey(String?)

    /// 命令对应的无头远程传输与工作区触碰规划输入。
    var commandPlan: HeadlessRepositoryCommandPlan {
        switch self {
        case .fetch(let fetch):
            .fetch(remote: fetch.remote)

        case .pull(let pull):
            .pull(remote: pull.remote, branch: pull.branch)

        case .push(let push):
            .push(remote: push.remote, branch: push.branch, destination: push.destination)

        case .publishBranch(let publish):
            .publishBranch(remote: publish.remote, branch: publish.branch, destination: publish.destination)

        case .pushRevision(_, let remote, _, _):
            .pushRevision(remote: remote)

        case .publishTag(_, let remote, _):
            .publishTag(remote: remote)

        case .deleteTags(_, let remote):
            .deleteTags(remote: remote)

        case .renameRemoteBranch(_, let remote, _):
            .renameRemoteBranch(remote: remote)

        case .createBranch(let creation):
            .localOnly(touchesWorkingCopy: creation.checkout)

        case .merge, .rebase:
            .localOnly(touchesWorkingCopy: true)

        case .svn(let operation, let remote, _):
            .svn(
                remote: remote,
                transfer: operation == .publish ? .push : (operation == .update ? .pull : .fetch),
                touchesWorkingCopy: operation == .update || operation == .publish
            )

        case .createTag,
             .renameLocalBranch,
             .renameRemote,
             .deleteRemoteBranches,
             .removeRemotes,
             .addRemoteRefspec,
             .replaceRemoteRefspec,
             .setRemoteURL,
             .setRepositoryDescription,
             .applyIdentity,
             .setLocalConfig,
             .setSigningKey:
            .localOnly(touchesWorkingCopy: false)
        }
    }

    /// 经由 ``HeadlessCommandPlan`` 派生的静态执行元数据（活动目标与工作区触碰标记）。
    var executionMeta: HeadlessRepositoryCommandExecutionMeta {
        HeadlessCommandPlan.executionMeta(for: commandPlan)
    }

    /// 命令关联的远端传输对象，用于 Activity 分类与显示。
    var activityTarget: ActivityTarget? {
        HeadlessCommandPlan.activityTarget(for: commandPlan)
    }

    /// 该命令是否会修改工作区文件或暂存区索引。
    var touchesWorkingCopy: Bool {
        executionMeta.touchesWorkingCopy
    }
}

// MARK: - Payloads

extension RepositoryCommand {
    /// 新建或跟踪分支的参数。
    struct BranchCreation: Sendable, Equatable {
        /// 新分支名。
        let name: String

        /// 起点提交或引用。
        let startingAt: String

        /// 是否建立跟踪关系。
        let track: Bool

        /// 创建后是否立即检出。
        let checkout: Bool

        /// 是否固定到侧边栏顶部。
        let pinned: Bool

        /// 父分支完整引用名；不设置父分支时为 nil。
        let parent: String?

        /// 是否从 “跟踪远端分支” 入口发起，用于区分操作描述符。
        var isTrackingRemote = false
    }

    /// 获取远端更新的参数。
    struct Fetch: Sendable, Equatable {
        /// 目标远端名；获取全部远端时为 nil。
        let remote: String?

        /// 是否清理已删除的远端跟踪分支。
        let prune: Bool

        /// 是否一并获取全部标签。
        let allTags: Bool

        /// 是否递归获取子模块。
        let submodules: Bool
    }

    /// 拉取远端分支的参数。
    struct Pull: Sendable, Equatable {
        /// 来源远端名。
        let remote: String?

        /// 来源远端上的完整分支引用名。
        let branch: String?

        /// 是否以变基方式整合远端提交。
        let rebase: Bool

        /// 是否校验合并提交签名。
        let verifySignatures: Bool

        /// 是否跳过 Git 钩子。
        let skipHooks: Bool
    }

    /// 推送本地分支的参数。
    struct Push: Sendable, Equatable {
        /// 本地源分支短名。
        let branch: String

        /// 目标远端名。
        let remote: String

        /// 远端目标分支短名。
        let destination: String

        /// 推送选项。
        let options: PushOptions

        /// 强推时的期望对象哈希；非强推时为 nil，期望远端不存在时为空串。
        let lease: String?
    }

    /// 发布本地分支到远端的参数。
    struct PublishBranch: Sendable, Equatable {
        /// 本地源分支短名。
        let branch: String

        /// 目标远端名。
        let remote: String

        /// 远端目标分支短名。
        let destination: String

        /// 发布后是否将目标设为上游。
        let setUpstream: Bool

        /// 是否跳过 Git 钩子。
        let skipHooks: Bool
    }

    /// 合并指定版本的参数。
    struct Merge: Sendable {
        /// 要合并进当前分支的版本。
        let revision: String

        /// 合并选项。
        let options: MergeOptions
    }
}
