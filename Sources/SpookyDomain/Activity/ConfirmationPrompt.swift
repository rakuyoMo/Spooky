import Foundation

// MARK: - ConfirmationPrompt

/// 会话与状态机向界面发出的结构化确认请求内容，由表现层按当前语言渲染标题、说明与按钮文案。
public enum ConfirmationPrompt: Equatable, Hashable, Sendable {
    /// 从 `.gitattributes` 移除一条 Git LFS 跟踪规则。
    case removeLFSPattern(String)

    /// 以确认时的 SVN URL 和范围发布当前分支。
    case publishSVN(url: String, count: Int)

    /// 删除一个或多个储藏。
    case deleteStashes(firstTitle: String, count: Int)

    /// 清除远端的独立 push 地址。
    case unsetRemotePushURL

    /// 删除远端的一条 fetch 或 push refspec。
    case deleteRemoteRefspec(refspec: String, push: Bool)

    /// 检出与远端分支同名的已有本地分支并将其上游设为该远端分支。
    case trackExistingBranch(branch: String, upstream: String)

    /// 将指定本地分支恢复到 Reflog 中的目标提交。
    case restoreReflog(branch: String, shortID: String, location: RepositoryLocation)

    /// 丢弃工作区全部或所选文件的改动。
    case discardChanges(all: Bool, paths: [String], location: RepositoryLocation, removal: FileRemoval)

    /// 丢弃 Diff 中选中的块或行。
    case discardSelection(location: RepositoryLocation)

    /// 在没有废纸篓的服务器上永久删除工作区文件。
    case deleteRemoteFiles(paths: [String], location: RepositoryLocation)

    /// 导出版本文件时覆盖目标目录中的同名条目。
    case overwriteExportedFiles(first: String, count: Int, folderName: String)

    /// 将身份档案写入仓库本地配置。
    case applyProfile(hasSigningKey: Bool, location: RepositoryLocation)

    /// 将身份档案写入本机或服务器的全局 Git 配置。
    case setGlobalUser(host: String?)

    /// 将单个或多个文件恢复到指定版本。
    case restoreFiles(paths: [String], shortRevision: String, location: RepositoryLocation)

    /// 定位到排在阈值之后的较旧提交前询问是否继续加载。
    case slowHistoryLookup(shortID: String, threshold: Int)
}

// MARK: - LocalLocationFailureReason

/// 服务器仓库本机挂载与目录核对失败的结构化原因。
public enum LocalLocationFailureReason: Equatable, Hashable, Sendable {
    /// SMB 挂载返回系统状态码及其可读描述。
    case smb(status: Int32, description: String)

    /// sshfs 挂载退出失败，保留原样标准错误（为空时按退出码渲染）。
    case sshfs(status: Int32, standardError: String)

    /// 挂载进程启动失败的系统说明。
    case launch(String)

    /// 挂载的共享里不包含目标仓库目录。
    case notInShare

    /// 选定或挂载的本机目录不是对应的服务器仓库。
    case folderRejected(abbreviatedPath: String, repositoryDisplayPath: String)

    /// 外部直接传入的原始说明文本。
    case raw(String)
}

// MARK: - RevealFinderIssue

/// 服务器仓库或工作树暂时不能在 Finder 中显示的结构化原因。
public enum RevealFinderIssue: Equatable, Hashable, Sendable {
    /// 手动指定或 sshfs 挂载的文件夹当前不存在。
    case folderMissing(abbreviatedPath: String)

    /// 上一次挂载失败。
    case failed(LocalLocationFailureReason)

    /// 仓库或工作树尚未挂载到本机。
    case notMounted(repositoryDisplayPath: String)

    /// 尚未连接到服务器或仍在查找挂载。
    case notConnected(host: String)
}

// MARK: - WorktreeRepairIssue

/// 修复工作树前校验选定目录不通过的结构化原因。
public enum WorktreeRepairIssue: String, CaseIterable, Codable, Equatable, Hashable, Sendable {
    /// 工作树仍然有效，不触发修复。
    case notNeeded

    /// 选定目录不存在。
    case directoryMissing

    /// 选定目录中缺少 `.git` 文件。
    case gitFileMissing

    /// `.git` 文件无法读取或格式无效。
    case gitFileUnreadable

    /// 选定目录属于另一个仓库。
    case otherRepository

    /// 无法完成校验或选定目录不可用于修复。
    case invalid
}
