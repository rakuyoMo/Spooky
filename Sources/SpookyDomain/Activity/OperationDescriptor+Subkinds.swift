import Foundation

// MARK: - WorkingCopyOperationKind

/// 工作区写入操作种类。
public enum WorkingCopyOperationKind: Codable, Equatable, Hashable, Sendable {
    /// 暂存文件。
    case stage

    /// 取消暂存文件。
    case unstage

    /// 丢弃改动。
    case discard

    /// 丢弃所选块。
    case discardChunk

    /// 丢弃单行。
    case discardLine

    /// 丢弃多行。
    case discardLines

    /// 暂存整块。
    case stageChunk

    /// 暂存单行。
    case stageLine

    /// 暂存多行。
    case stageLines

    /// 取消暂存整块。
    case unstageChunk

    /// 取消暂存单行。
    case unstageLine

    /// 取消暂存多行。
    case unstageLines

    /// 新建提交。
    case commit

    /// 修补上次提交。
    case amend

    /// 继续进行中的操作。
    case continueOperation

    /// 中止进行中的操作。
    case abortOperation

    /// 跳过当前冲突提交。
    case skipOperation

    /// 按指定一侧版本解决冲突。
    case resolveConflict(ConflictSideLabel)

    /// 恢复冲突文件的指定版本或重新生成冲突标记。
    case restoreConflict(ConflictRestoreKind)
}

// MARK: - ConflictRestoreKind

/// 恢复冲突文件版本的操作目标。
public enum ConflictRestoreKind: Codable, Equatable, Hashable, Sendable {
    /// 重新生成未合并冲突标记，保留作用对象的名称或计数供显示。
    case unmerged(itemName: String?, count: Int)

    /// 恢复为我方或对方版本。
    case version(ConflictSideLabel)

    /// 恢复为共同祖先版本。
    case ancestor
}

// MARK: - FileOperationKind

/// 工作区文件级操作与导出种类。
public enum FileOperationKind: Codable, Equatable, Hashable, Sendable {
    /// 停止跟踪文件。
    case untrack

    /// 移入废纸篓。
    case trash

    /// 永久删除文件。
    case delete

    /// 移动或重命名文件。
    case move

    /// 恢复文件到指定版本。
    case revert

    /// 加入 `.gitignore`。
    case ignore

    /// 加入 `.git/info/exclude`。
    case exclude

    /// 设置 assume-unchanged 标记。
    case setAssumeUnchanged

    /// 取消 assume-unchanged 标记。
    case unsetAssumeUnchanged

    /// 应用补丁。
    case applyPatch

    /// 恢复提交中的文件。
    case restoreFile

    /// 导出提交补丁。
    case formatPatch

    /// 导出文件。
    case exportFiles

    /// 创建归档包。
    case createArchive

    /// 用外部编辑器打开仓库文件。
    case openInEditor

    /// 将外部编辑器的临时副本写回服务器仓库。
    case saveCopy(fileName: String)
}

// MARK: - BranchOperationKind

/// 分支管理与分支整理操作种类。
public enum BranchOperationKind: Codable, Equatable, Hashable, Sendable {
    /// 新建分支。
    case create

    /// 跟踪远端分支。
    case track

    /// 检出具名分支。
    case checkoutNamed(String)

    /// 快进具名分支。
    case fastForward(String)

    /// 设置上游跟踪分支。
    case setTracking

    /// 移除上游跟踪分支。
    case removeTracking

    /// 设置父分支。
    case setParent

    /// 移除父分支。
    case removeParent

    /// 删除单个分支。
    case delete

    /// 删除多个分支。
    case deleteMultiple

    /// 删除单个远端分支。
    case deleteRemote

    /// 删除多个远端分支。
    case deleteRemoteMultiple

    /// 重命名分支。
    case rename

    /// 重命名远端分支。
    case renameRemote

    /// 固定分支。
    case pin

    /// 取消固定分支。
    case unpin

    /// 归档分支。
    case archive

    /// 取消归档分支。
    case unarchive

    /// 自动归档分支。
    case autoArchive

    /// 设置跳过自动归档。
    case skipAutoArchive

    /// 标记为已审查。
    case markReviewed

    /// 更新分支。
    case updateBranch

    /// 解决分支冲突。
    case resolveConflicts
}

// MARK: - TagOperationKind

/// 标签管理操作种类。
public enum TagOperationKind: Codable, Equatable, Hashable, Sendable {
    /// 新建标签。
    case create

    /// 发布单个标签。
    case publish

    /// 删除单个标签。
    case delete

    /// 删除多个标签。
    case deleteMultiple

    /// 推送全部标签到指定远端。
    case pushAll(remote: String)
}

// MARK: - RemoteOperationKind

/// 远端配置管理操作种类。
public enum RemoteOperationKind: Codable, Equatable, Hashable, Sendable {
    /// 添加远端。
    case add

    /// 重命名远端。
    case rename

    /// 删除单个远端。
    case remove

    /// 删除多个远端。
    case removeMultiple

    /// 修改 fetch 地址。
    case editFetchURL

    /// 修改 push 地址。
    case editPushURL

    /// 清除独立 push 地址。
    case unsetPushURL

    /// 添加 fetch refspec。
    case addFetchRefspec

    /// 添加 push refspec。
    case addPushRefspec

    /// 修改 fetch refspec。
    case editFetchRefspec

    /// 修改 push refspec。
    case editPushRefspec

    /// 删除 fetch refspec。
    case deleteFetchRefspec

    /// 删除 push refspec。
    case deletePushRefspec

    /// 切换是否跳过全部获取。
    case skipFetchAll
}

// MARK: - SyncOperationKind

/// 同步、获取、拉取、推送、合并与变基操作种类。
public enum SyncOperationKind: Codable, Equatable, Hashable, Sendable {
    /// 获取。
    case fetch

    /// 快速获取。
    case quickFetch

    /// 自动获取。
    case autoFetch

    /// 拉取。
    case pull

    /// 快速拉取。
    case quickPull

    /// 推送分支。
    case push

    /// 推送当前 HEAD 分支。
    case pushHead

    /// 快速推送。
    case quickPush

    /// 强推。
    case forcePush

    /// 推送指定版本到目标引用。
    case pushRevision

    /// 发布分支。
    case publishBranch

    /// 同步。
    case sync

    /// 合并。
    case merge

    /// 快速合并。
    case quickMerge

    /// 变基当前分支。
    case rebaseHead

    /// 快速变基。
    case quickRebase
}

// MARK: - RewriteOperationKind

/// 历史改写与 Reflog 操作种类。
public enum RewriteOperationKind: Codable, Equatable, Hashable, Sendable {
    /// 反转提交。
    case revert

    /// 摘取提交。
    case cherryPick

    /// 重置当前分支。
    case reset

    /// 检出版本。
    case checkout

    /// 变基到指定目标。
    case rebaseOnto

    /// 压缩提交。
    case squash

    /// Fixup 提交。
    case fixup

    /// 编辑提交。
    case edit

    /// 改写提交信息。
    case reword

    /// 修补历史提交。
    case amend

    /// 丢弃提交。
    case drop

    /// 移动提交。
    case move

    /// 自动压缩提交。
    case autosquash

    /// 从 Reflog 恢复提交。
    case restoreReflog
}

// MARK: - StashOperationKind

/// 储藏操作种类。
public enum StashOperationKind: Codable, Equatable, Hashable, Sendable {
    /// 保存储藏。
    case save

    /// 创建工作区快照储藏。
    case snapshot

    /// 应用储藏。
    case apply

    /// 应用储藏中的单个文件。
    case applyFile

    /// 删除单个储藏。
    case delete

    /// 删除多个储藏。
    case deleteMultiple
}

// MARK: - SubmoduleOperationKind

/// 子模块管理操作种类。
public enum SubmoduleOperationKind: Codable, Equatable, Hashable, Sendable {
    /// 添加子模块。
    case add

    /// 获取单个子模块。
    case fetch

    /// 获取全部子模块。
    case fetchAll

    /// 更新单个子模块。
    case update

    /// 更新全部子模块。
    case updateAll

    /// 初始化子模块。
    case initialize

    /// 同步子模块地址。
    case synchronize

    /// 修改子模块地址。
    case editURL

    /// 设置或清除子模块 fetch 递归选项。
    case setFetchMode(isUnset: Bool)

    /// 设置或清除子模块忽略选项。
    case setIgnoreMode(isUnset: Bool)

    /// 设置或清除子模块更新策略。
    case setUpdateStrategy(isUnset: Bool)

    /// 检出子模块指定版本。
    case checkoutRevision

    /// 移动子模块。
    case move

    /// 重命名子模块。
    case rename

    /// 删除子模块。
    case delete

    /// 修复子模块。
    case repair
}

// MARK: - WorktreeOperationKind

/// 工作树管理操作种类。
public enum WorktreeOperationKind: Codable, Equatable, Hashable, Sendable {
    /// 添加工作树。
    case add

    /// 移动工作树。
    case move

    /// 删除工作树。
    case remove

    /// 修复工作树。
    case repair
}

// MARK: - LFSOperationKind

/// Git LFS 操作种类。
public enum LFSOperationKind: Codable, Equatable, Hashable, Sendable {
    /// 启用 Git LFS。
    case enable

    /// 更新 Git LFS 钩子。
    case update

    /// 跟踪 LFS 模式。
    case track

    /// 移除 LFS 跟踪模式。
    case remove

    /// 获取 LFS 对象。
    case fetch

    /// 拉取 LFS 对象。
    case pull

    /// 推送 LFS 对象。
    case push
}

// MARK: - SettingsOperationKind

/// 仓库设置、提交身份与外部工具操作种类。
public enum SettingsOperationKind: Codable, Equatable, Hashable, Sendable {
    /// 写入仓库本地配置或描述。
    case write

    /// 编辑仓库描述。
    case editDescription

    /// 编辑仓库本地提交身份。
    case editIdentity

    /// 清除仓库本地提交身份。
    case clearIdentity

    /// 应用提交身份档案。
    case applyProfile

    /// 设置全局提交人身份。
    case setGlobalUser

    /// 打开外部合并工具。
    case openMergeTool
}

// MARK: - HostingOperationKind

/// 托管服务 API 与拉取请求操作种类。
public enum HostingOperationKind: Codable, Equatable, Hashable, Sendable {
    /// 校验托管账号凭证。
    case verifyAccount

    /// 加载可建仓的所有者列表。
    case loadOwners

    /// 检查托管服务中同名仓库是否存在。
    case checkRepositoryName

    /// 发布本地仓库到托管服务。
    case publishRepository

    /// 发布仓库后推送初始分支。
    case publishPush

    /// 加载流水线检查状态。
    case loadChecks

    /// 加载单条检查日志。
    case loadCheckLog

    /// 读取运行中的作业步骤。
    case loadCheckSteps

    /// 加载仓库标签列表。
    case loadLabels

    /// 加载仓库议题列表。
    case loadIssues

    /// 加载仓库成员列表。
    case loadMembers

    /// 为请求添加标签。
    case addLabel(String)

    /// 为请求移除标签。
    case removeLabel(String)

    /// 新建标签。
    case createLabel

    /// 读取合并请求选项。
    case loadMergeOptions

    /// 依赖服务术语（Pull Request / Merge Request）的请求操作。
    case pullRequest(PullRequestOperationKind, service: HostingService)
}

// MARK: - PullRequestOperationKind

/// 按托管服务术语（PR / MR）命名的请求操作。
public enum PullRequestOperationKind: Codable, Equatable, Hashable, Sendable {
    /// 加载请求列表。
    case load

    /// 加载单个请求详情。
    case loadDetail

    /// 创建请求。
    case create(instance: HostingInstance?)

    /// 编辑请求。
    case edit(instance: HostingInstance, reference: String)

    /// 发表评论。
    case comment(instance: HostingInstance)

    /// 编辑评论。
    case editComment

    /// 回复评论。
    case replyComment

    /// 删除评论。
    case deleteComment(instance: HostingInstance)

    /// 编辑描述。
    case editDescription

    /// 编辑标题。
    case editTitle

    /// 关闭请求。
    case close(instance: HostingInstance)

    /// 合并 / 接受请求。
    case accept(instance: HostingInstance)

    /// 取回请求源分支提交。
    case fetchHead(reference: String)

    /// 检出请求到本地分支。
    case checkout
}

// MARK: - ReadOperationKind

/// 仓库只读操作的种类。
public enum ReadOperationKind: Codable, Equatable, Hashable, Sendable {
    /// 读取工作区状态。
    case status

    /// 读取提交历史。
    case commits

    /// 统计提交总数。
    case commitCount

    /// 读取分支清单。
    case branches

    /// 读取远端清单。
    case remotes

    /// 读取标签清单。
    case tags

    /// 读取储藏清单。
    case stashes

    /// 读取子模块清单。
    case submodules

    /// 读取工作树清单。
    case worktrees

    /// 读取嵌套仓库清单。
    case nestedRepositories

    /// 读取暂存侧 Diff。
    case stagedDiff

    /// 读取未暂存侧 Diff。
    case unstagedDiff

    /// 读取文件内容。
    case blob

    /// 读取文件逐行归属。
    case blame

    /// 读取提交文件补丁。
    case commitDiffs
}
