import Foundation

// MARK: - OperationDescriptor

/// 与语言无关的结构化操作描述符：覆盖写操作、只读记录、托管服务请求与撤销 / 重做，由 UI 壳层按当前语言渲染标题。
public indirect enum OperationDescriptor: Codable, Equatable, Hashable, Sendable {
    /// 工作区暂存、提交、丢弃与冲突解决操作。
    case workingCopy(WorkingCopyOperationKind)

    /// 工作区文件操作、补丁与导出。
    case files(FileOperationKind)

    /// 分支创建、检出、整理与归档操作。
    case branch(BranchOperationKind)

    /// 标签创建、发布与删除操作。
    case tag(TagOperationKind)

    /// 远端配置与引用规则管理操作。
    case remote(RemoteOperationKind)

    /// 获取、拉取、推送、合并、变基与同步操作。
    case sync(SyncOperationKind)

    /// 与 SVN 同步或核对发布结果。
    case svn(SVNOperation)

    /// 历史改写与 Reflog 恢复操作。
    case rewrite(RewriteOperationKind)

    /// 储藏操作。
    case stash(StashOperationKind)

    /// 子模块操作。
    case submodule(SubmoduleOperationKind)

    /// 工作树操作。
    case worktree(WorktreeOperationKind)

    /// Git LFS 操作。
    case lfs(LFSOperationKind)

    /// 仓库设置、提交身份与外部工具操作。
    case settings(SettingsOperationKind)

    /// 托管服务 API 与拉取请求操作。
    case hosting(HostingOperationKind)

    /// Activity Repository 页记录的仓库读取操作。
    case read(ReadOperationKind)

    /// 撤销指定操作。
    case undo(Self)

    /// 重做指定操作。
    case redo(Self)

    /// 原始文本操作名（用于测试夹具或未结构化的自定义名称）。
    case custom(String)

    /// 供诊断日志记录的稳定操作类别名，不含分支名、文件名或远端名等用户数据。
    public var logName: String {
        switch self {
        case .workingCopy: "workingCopy"
        case .files: "files"
        case .branch: "branch"
        case .tag: "tag"
        case .remote: "remote"
        case .sync: "sync"
        case .svn: "svn"
        case .rewrite: "rewrite"
        case .stash: "stash"
        case .submodule: "submodule"
        case .worktree: "worktree"
        case .lfs: "lfs"
        case .settings: "settings"
        case .hosting: "hosting"
        case .read: "read"
        case .undo(let inner): "undo.\(inner.logName)"
        case .redo(let inner): "redo.\(inner.logName)"
        case .custom: "custom"
        }
    }
}

// MARK: - WorkspaceProgressDescriptor

/// 占用工作区时的整页进度描述符，由 UI 壳层渲染为本地化进度标题。
public enum WorkspaceProgressDescriptor: Codable, Equatable, Hashable, Sendable {
    /// 正在检出指定分支。
    case checkoutBranch(String)

    /// 正在检出指定提交或引用。
    case checkoutRevision(String)

    /// 正在合并。
    case merge

    /// 正在变基。
    case rebase

    /// SVN 操作正在更新工作区。
    case svn(SVNOperation)

    /// 正在重置。
    case reset

    /// 正在执行同步中的拉取步骤。
    case syncPull
}

// MARK: - UndoBlockedReason

/// 撤销或重做栈顶有记录但此刻无法执行的结构化原因。
public enum UndoBlockedReason: String, CaseIterable, Codable, Equatable, Hashable, Sendable {
    /// 仓库正有用户写操作、刷新或进行中的合并 / 变基等操作。
    case busy

    /// 服务器仓库已断开或上次中断的写入尚未核对。
    case disconnected

    /// 仓库当前状态与撤销记录预期不符。
    case changed
}

// MARK: - PostUndoEffect

/// 反向操作在撤销或重做成功后需执行的窗口状态调整，取代对会话的闭包引用。
public enum PostUndoEffect: Equatable, Hashable, Sendable {
    /// 当前选中远端等于 `whenSelected` 时，将其切换为 `target`。
    case selectRemote(_ target: String, whenSelected: String)
}

// MARK: - ConflictSideLabel

/// 冲突解决中我方 / 对方来源的结构化标识。
public enum ConflictSideLabel: Codable, Equatable, Hashable, Sendable {
    /// 已解析出的分支或提交显示名。
    case named(String)

    /// 来自补丁或储藏应用的对方版本（无进行中操作）。
    case applied

    /// 当前仓库尚无 HEAD。
    case noHead
}
