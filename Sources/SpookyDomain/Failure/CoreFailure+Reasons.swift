import Foundation

// MARK: - FailureReason

/// 与语言无关的结构化错误原因，由表现层的本地化器映射为对应语言的标题与恢复说明。
public indirect enum FailureReason: Equatable, Sendable {
    /// Git 命令与运行环境错误。
    case git(GitFailureReason)

    /// 远端 SSH 连接与体检错误。
    case remote(RemoteConnectionError.Kind)

    /// 工作区、补丁与文件操作错误。
    case workingCopy(WorkingCopyFailureReason)

    /// 储藏错误。
    case stash(StashFailureReason)

    /// 重写与变基错误。
    case rewrite(RewriteFailureReason)

    /// 分支、标签与远端引用错误。
    case reference(ReferenceFailureReason)

    /// 子模块错误。
    case submodule(SubmoduleFailureReason)

    /// 撤销与重做前提不符错误。
    case undo(UndoFailureReason)

    /// 托管服务 API、钥匙串与拉取请求错误。
    case hosting(HostingFailureReason)

    /// 本地配置与用户数据持久化存储错误。
    case persistence(PersistenceFailureReason)

    /// 主机目录、Git LFS、外部工具与导出错误。
    case machine(MachineFailureReason)

    /// 本机 git-svn 操作的失败原因。
    case svn(SVNFailure)

    /// 输出解析失败。
    case parseFailure

    /// 同步要求当前处于具名分支。
    case requiresBranch

    /// 用户取消。
    case cancelled
}

// MARK: - GitFailureReason

/// Git 执行与打开前置校验相关的结构化失败原因。
public enum GitFailureReason: Equatable, Sendable {
    /// 远端拒绝推送。
    case pushRejected

    /// 远端认证失败。
    case authenticationFailed

    /// 找不到远端。
    case remoteNotFound

    /// 连接超时。
    case connectionTimedOut

    /// 无法连接远端。
    case connectionUnavailable

    /// 当前分支未设置上游。
    case noUpstream

    /// 删除未合并分支，携带命令中要删除的分支数量与是否有专门恢复说明。
    case unmergedBranches(count: Int, hasHelp: Bool)

    /// 本地未提交改动挡住了操作，携带被挡住的操作类别。
    case dirtyWorkingCopy(BlockedOperation)

    /// 提交或标签签名失败。
    case signingFailed

    /// 仓库索引锁文件已存在，携带解析出的锁文件路径；无法识别时为 nil。
    case indexLocked(lockPath: String?)

    /// 通用 Git 命令失败。
    case commandFailed

    /// Git 进程启动失败。
    case launchFailed

    /// Git 进程管道读写失败。
    case processIOFailed

    /// 找不到 Git LFS，标明仓库是否位于服务器。
    case lfsUnavailable(remote: Bool)

    /// 所选路径不是 Git 仓库。
    case notRepository

    /// 所选路径不是工作区（如裸仓库）。
    case notWorkingTree

    /// 仓库路径不存在或不可访问。
    case pathUnavailable

    /// 仓库所有权不安全。
    case unsafeRepository

    /// 命令输出超过读取上限。
    case outputLimitExceeded

    /// 所选本机 Git 程序不可用。
    case gitProgramUnavailable

    /// 本机或远端 Git 版本低于最低要求。
    case unsupportedGitVersion
}

// MARK: - WorkingCopyFailureReason

/// 工作区、补丁、冲突与文件删除相关的结构化失败原因。
public indirect enum WorkingCopyFailureReason: Equatable, Sendable {
    /// 补丁快照已过期。
    case staleSnapshot

    /// 所选块或行无效。
    case invalidSelection

    /// 不支持对该文件执行补丁操作。
    case unsupportedFile

    /// 忽略空白模式下补丁匹配不一致。
    case whitespaceMismatch

    /// 路径含 SFTP 不支持的字符。
    case unsupportedPath

    /// 文件体积超出读取上限。
    case fileTooLarge

    /// 服务器上没有可用废纸篓。
    case trashUnavailable

    /// 废纸篓中待还原项已不可用。
    case trashedItemsUnavailable

    /// 补丁前像不符。
    case patchPreimageMismatch

    /// 移动或重命名目标已存在。
    case destinationExists

    /// 冲突向导写入前提不满足。
    case conflictVersion

    /// 指定版本中不存在该文件。
    case missingFileInRevision

    /// 文件删除未全部完成：携带是否全部移出磁盘、已移出路径与底层失败。
    case fileDeletion(removedAll: Bool, removedPaths: [String], underlying: CoreFailure)
}

// MARK: - StashFailureReason

/// 储藏与自动储藏相关的结构化失败原因。
public indirect enum StashFailureReason: Equatable, Sendable {
    /// 工作区没有可储藏的改动。
    case noLocalChanges

    /// 储藏已变动。
    case stashChanged

    /// 应用储藏时产生冲突。
    case conflicts

    /// 自动储藏后执行主操作失败，携带底层失败。
    case operationFailed(underlying: CoreFailure?)

    /// 自动储藏后主操作停在冲突上。
    case operationConflicts

    /// 主操作后恢复自动储藏失败，携带底层失败。
    case reapplyFailed(underlying: CoreFailure?)
}

// MARK: - RewriteFailureReason

/// 历史改写相关的结构化失败原因。
public enum RewriteFailureReason: Equatable, Sendable {
    /// 提交序列发生变化。
    case sequenceChanged

    /// 范围内包含合并提交。
    case mergeCommitsInRange

    /// 所选提交不在当前 HEAD 历史中。
    case notInHead

    /// 根提交不支持该改写操作。
    case rootCommit

    /// 没有可自动压缩的提交。
    case nothingToAutosquash

    /// 所选提交集合无效。
    case invalidSelection
}

// MARK: - ReferenceFailureReason

/// 引用、分支与远端管理相关的结构化失败原因。
public enum ReferenceFailureReason: Equatable, Sendable {
    /// 引用名称不合法，携带具体原因。
    case invalidName(ReferenceNameProblem?)

    /// refspec 不合法。
    case invalidRefspec

    /// 远端地址不合法。
    case invalidURL

    /// 分支已与上游分叉，无法快进。
    case diverged

    /// 不能删除当前检出的分支。
    case currentBranch

    /// 远端已存在同名分支。
    case remoteBranchExists

    /// 远端地址无法转为网页链接。
    case noWebAddress

    /// 新建分支成功但检出失败。
    case createdBranchCheckoutFailed

    /// 分支已在其它工作树中检出。
    case checkedOutInWorktree

    /// 设置跟踪分支成功但检出失败。
    case trackingCheckoutFailed
}

// MARK: - SubmoduleFailureReason

/// 子模块管理相关的结构化失败原因。
public enum SubmoduleFailureReason: Equatable, Sendable {
    /// 子模块 Git 目录已存在。
    case gitDirectoryExists

    /// 子模块工作区存在未提交改动。
    case localModifications

    /// 子模块名称已被占用。
    case nameInUse

    /// 子模块缺少远端地址。
    case missingRemoteURL
}

// MARK: - UndoFailureReason

/// 撤销与重做被拒绝时的结构化失败原因。
public enum UndoFailureReason: Equatable, Sendable {
    /// 仓库状态已被外部改动。
    case repositoryChanged

    /// 包含无法找回内容的未跟踪文件。
    case untrackedFiles

    /// 存在隐藏的忽略文件或其它改动。
    case hiddenChanges

    /// 仓库正处于进行中的操作。
    case operationInProgress

    /// 存在尚未解决的冲突。
    case unresolvedConflicts

    /// 移入废纸篓的项已无法移回原位。
    case trashedItemsUnavailable
}

// MARK: - HostingFailureReason

/// 托管服务 API、账号凭据与拉取请求相关的结构化失败原因。
public enum HostingFailureReason: Equatable, Sendable {
    /// 令牌无效或已过期。
    case unauthorized

    /// 权限不足。
    case forbidden

    /// 触发接口速率限制，携带解除时间。
    case rateLimited(resetAt: Date?)

    /// 资源不存在。
    case notFound

    /// 服务端拒绝请求。
    case rejected

    /// 合并存在冲突。
    case mergeConflict

    /// 服务端合并失败。
    case mergeFailed

    /// 托管服务内部错误。
    case server

    /// 无法连接托管服务。
    case unreachable

    /// 证书不受信任。
    case certificate

    /// 托管服务版本不兼容。
    case incompatible

    /// 设备授权已过期。
    case authorizationExpired

    /// 设备授权被用户拒绝。
    case authorizationDenied

    /// 重新认证返回的账号与原账号不一致。
    case differentUser

    /// 用户名或密码被拒绝。
    case passwordRejected

    /// 实例要求提供 OAuth 客户端凭据。
    case clientCredentialsRequired

    /// 实例不支持密码换令牌授权。
    case passwordGrantUnsupported

    /// 系统钥匙串读写失败。
    case keychain

    /// 检出拉取请求时本地同名分支指向其它提交。
    case pullRequestBranchMismatch

    /// 托管服务已不再保留请求的源分支引用。
    case pullRequestHeadUnavailable
}

// MARK: - MachineFailureReason

/// 主机目录操作、Git LFS、外部工具启动与导出相关的结构化失败原因。
public enum MachineFailureReason: Equatable, Sendable {
    /// 打开终端失败。
    case terminalLaunch

    /// 启动外部对比或合并工具失败。
    case externalToolLaunch

    /// 所选外部对比或合并工具未安装。
    case externalToolNotInstalled(String)

    /// 执行自定义工具栏脚本失败。
    case customToolbarScript

    /// 目标路径必须是绝对路径。
    case hostAbsolutePathRequired

    /// 目标目录不存在。
    case hostMissingDirectory

    /// 目标路径不是目录。
    case hostNotDirectory

    /// 目标目录无权访问。
    case hostPermissionDenied

    /// 磁盘访问权限被系统拒绝。
    case hostDiskAccessDenied

    /// 目标主机上未找到 Git LFS（用于克隆等主机级操作）。
    case hostLFSUnavailable

    /// 仍存在 Git LFS 跟踪模式。
    case lfsPatternsRemain

    /// 导出部分条目失败。
    case partialExport
}

// MARK: - PersistenceFailureReason

/// 应用本地配置与用户数据存储相关的结构化失败原因。
public enum PersistenceFailureReason: Equatable, Sendable {
    /// 磁盘数据文件损坏或结构版本不兼容，已保护原始文件。
    case corruptedData

    /// 检测到不可自动合并的并发写入冲突。
    case conflict

    /// 持久化目录锁或文件写入失败。
    case writeFailed

    /// 书签目标文件夹无效、形成环或超过最大嵌套深度。
    case invalidBookmarkTarget

    /// 远端手动关联所选的托管账号不存在或已被移除。
    case invalidAssociationAccount

    /// 账号存储写入失败后，回滚已写入的钥匙串凭据同样失败。
    case secretRollbackFailed

    /// 账号已从应用移除，但清理钥匙串旧凭据失败（可在设置页重试清理）。
    case credentialCleanupFailed
}
