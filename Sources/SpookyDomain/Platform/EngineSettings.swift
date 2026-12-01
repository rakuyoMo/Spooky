import Foundation

// MARK: - ServerConfirmationKind

/// 服务器仓库里删除或覆盖文件前的确认种类，偏好键为 false 时不再确认。
public enum ServerConfirmationKind: String, CaseIterable, Codable, Equatable, Hashable, Sendable {
    /// 丢弃块或行，覆盖服务器上的文件内容。
    case discardChunks

    /// 丢弃所选文件或全部改动。
    case discardChanges

    /// 服务器上没有可用的废纸篓时永久删除文件。
    case deletePermanently

    /// 把文件恢复到某个版本，覆盖服务器上的文件。
    case restoreFiles

    /// 对应的持久化键名。
    public var key: String {
        switch self {
        case .discardChunks: EngineSettingsKey.warnsDiscardingChunks
        case .discardChanges: EngineSettingsKey.serverWarnsDiscardingChanges
        case .deletePermanently: EngineSettingsKey.serverWarnsDeletingPermanently
        case .restoreFiles: EngineSettingsKey.serverWarnsRestoringFiles
        }
    }
}

// MARK: - EngineSettingsKey

/// 核心运行配置与跨平台用户数据的持久化键名清单，沿用现有键名以保持存量数据兼容。
public enum EngineSettingsKey {
    /// 历史分页大小。
    public static let historyPageSize = "historyPageSize"

    /// 大 Diff 警告阈值（KiB）。
    public static let diffWarningKilobytes = "diffWarningKilobytes"

    /// Diff 是否忽略空白变化。
    public static let diffIgnoresWhitespace = "diffIgnoresWhitespace"

    /// Diff 上下文行数。
    public static let diffContextLines = "diffContextLines"

    /// 自动获取间隔（秒）。
    public static let autoFetchInterval = "autoFetchInterval"

    /// 进入仓库视图时是否立即获取。
    public static let fetchOnEnterRepository = "fetchOnEnterRepository"

    /// 各仓库远端上次获取时刻。
    public static let remoteLastFetch = "remoteLastFetch"

    /// 检出、拉取或合并后是否自动更新子模块。
    public static let submoduleAlwaysUpdate = "alwaysUpdateSubmodules"

    /// 默认合并提交 Diff 模式。
    public static let defaultMergeDiffMode = "historyMergeDiffMode"

    /// 本机文件监听与远端轮询是否自动刷新仓库。
    public static let autoReloadRepository = "autoReloadRepository"

    /// 被本地改动挡住时是否询问自动储藏。
    public static let offerAutoStash = "offerAutoStash"

    /// 自动或手动储藏是否包含未跟踪文件。
    public static let stashIncludeUntracked = "stashIncludeUntracked"

    /// 丢弃块或行前是否确认。
    public static let warnsDiscardingChunks = "workingCopyWarnDiscardingChunks"

    /// 服务器上丢弃改动前是否确认。
    public static let serverWarnsDiscardingChanges = "serverWarnsDiscardingChanges"

    /// 服务器上永久删除前是否确认。
    public static let serverWarnsDeletingPermanently = "serverWarnsDeletingPermanently"

    /// 服务器上恢复文件前是否确认。
    public static let serverWarnsRestoringFiles = "serverWarnsRestoringFiles"

    /// 提交空变更前是否警告。
    public static let warnsEmptyCommit = "workingCopyWarnsEmptyCommit"

    /// 导出补丁时是否省略 `a/` `b/` 前缀。
    public static let omitsPatchPrefixes = "savePatchOmitPrefixes"

    /// 工作区列表是否显示忽略文件。
    public static let workingCopyShowIgnored = "workingCopyShowIgnored"

    /// 工作区列表是否显示 assume-unchanged 文件。
    public static let workingCopyShowAssumeUnchanged = "workingCopyShowAssumeUnchanged"

    /// 工作区列表是否仅显示冲突文件。
    public static let workingCopyShowOnlyConflicts = "workingCopyShowOnlyConflicts"

    /// 获取对话框是否默认获取全部远端。
    public static let fetchAllRemotes = "fetchAllRemotes"

    /// 获取时是否清理已删除远端跟踪分支。
    public static let fetchPrune = "fetchPrune"

    /// 获取时是否递归获取子模块。
    public static let fetchSubmodules = "fetchSubmodules"

    /// 拉取时是否以变基代替合并。
    public static let pullUseRebase = "pullUseRebase"

    /// 拉取时是否校验提交签名。
    public static let pullVerifySignatures = "pullVerifySignatures"

    /// 推送时是否推送全部标签。
    public static let pushAllTags = "pushAllTags"

    /// 推送时是否递归处理子模块。
    public static let pushRecurseSubmodules = "pushRecurseSubmodules"

    /// 推送子模块的递归模式。
    public static let pushSubmoduleMode = "pushSubmoduleMode"

    /// 合并时是否始终生成合并提交。
    public static let mergeAlwaysCreateCommit = "mergeAlwaysCreateCommit"

    /// 合并时是否自动提交。
    public static let mergeAutoCommit = "mergeAutoCommit"

    /// 合并时是否校验提交签名。
    public static let mergeVerifySignatures = "mergeVerifySignatures"

    /// 本机 SSH 主机别名记录。
    public static let sshHostAliases = "sshHostAliases"

    /// 判定陈旧分支的月数。
    public static let staleBranchInterval = "staleBranchInterval"

    /// 提交信息含注释行时是否询问。
    public static let commitWarnsComments = "commitWarnsComments"

    /// 提交信息含注释行时是否直接删去。
    public static let commitStripsComments = "commitStripsComments"

    /// 提交时是否追加 Signed-off-by 尾注。
    public static let commitSignOff = "commitSignOff"
}

// MARK: - EngineSettings

/// 核心运行配置快照（Category B）：由引擎统一经 ``PersistencePort`` 加载与更新，替代业务层零散直读与隐式偏好通知。
public struct EngineSettings: Equatable, Sendable {
    /// 允许配置的自动获取间隔选项（秒）；0 表示仅手动获取。
    public static let allowedAutoFetchIntervals = [0, 300, 600, 1800, 3600]

    /// 自动获取默认间隔（秒）。
    public static let defaultAutoFetchInterval = 1800

    /// 历史分页允许配置的每页条数选项。
    public static let allowedHistoryPageSizes = [100, 200, 500, 1000]

    /// 历史分页默认大小。
    public static let defaultHistoryPageSize = 100

    /// 大 Diff 默认警告阈值（KiB）。
    public static let defaultDiffWarningKilobytes = 20_000

    /// 陈旧分支阈值的允许月数选项。
    public static let allowedStaleBranchMonths = [1, 2, 3, 4, 6, 9, 12, 18, 24]

    /// 陈旧分支阈值的默认月数。
    public static let defaultStaleBranchMonths = 6

    /// 历史分页每次读取的提交数。
    public var historyPageSize: Int

    /// 大 Diff 警告阈值（KiB）。
    public var diffWarningKilobytes: Int

    /// 全局 Diff 选项（是否忽略空白与上下文行数）。
    public var diffOptions: DiffOptions

    /// 自动获取周期（秒），0 表示仅手动获取。
    public var autoFetchInterval: Int

    /// 进入仓库视图时是否立即获取。
    public var fetchesOnEnter: Bool

    /// 检出 / 拉取 / 合并后是否自动更新子模块。
    public var autoUpdatesSubmodules: Bool

    /// 默认合并提交 Diff 模式。
    public var defaultMergeDiffMode: MergeDiffMode

    /// 本机文件监听与服务器轮询是否自动刷新仓库。
    public var autoReloadsRepository: Bool

    /// 写操作被本地改动挡住时是否询问自动储藏。
    public var offersAutoStash: Bool

    /// 储藏时是否包含未跟踪文件。
    public var stashIncludesUntracked: Bool

    /// 提交空变更前是否警告。
    public var warnsEmptyCommit: Bool

    /// 导出补丁时是否省略路径前缀。
    public var omitsPatchPrefixes: Bool

    /// 工作区列表是否显示忽略文件。
    public var showsIgnoredFiles: Bool

    /// 工作区列表是否显示 assume-unchanged 文件。
    public var showsAssumeUnchangedFiles: Bool

    /// 工作区列表是否仅显示冲突文件。
    public var showsOnlyConflictFiles: Bool

    /// 获取是否覆盖全部远端。
    public var fetchAllRemotes: Bool

    /// 获取是否清理远端已删除引用。
    public var fetchPrune: Bool

    /// 获取是否递归子模块。
    public var fetchSubmodules: Bool

    /// 拉取是否使用变基。
    public var pullUseRebase: Bool

    /// 拉取是否校验提交签名。
    public var pullVerifySignatures: Bool

    /// 推送的附带选项。
    public var pushOptions: PushOptions

    /// 合并的显式选项。
    public var mergeOptions: MergeOptions

    /// 各项确认对话框的启用状态。
    public var confirmations: [ServerConfirmationKind: Bool]

    /// 判定陈旧分支的月数阈值。
    public var staleBranchMonths: Int

    /// 提交信息含注释行时是否先弹窗提示。
    public var warnsCommitComments: Bool

    /// 提交信息含注释行时是否自动去除注释行。
    public var stripsCommitComments: Bool

    /// 提交时是否自动追加 Signed-off-by 尾注。
    public var addsCommitSignOff: Bool

    /// 从持久化端口读取当前核心运行配置快照。
    public static func load(from persistence: any PersistencePort) -> Self {
        let configuredPageSize = persistence.integer(forKey: EngineSettingsKey.historyPageSize) ?? 0
        let pageSize = allowedHistoryPageSizes.contains(configuredPageSize)
            ? configuredPageSize
            : defaultHistoryPageSize

        let diffThreshold = persistence.integer(forKey: EngineSettingsKey.diffWarningKilobytes)
            ?? defaultDiffWarningKilobytes

        let storedContext = persistence.integer(forKey: EngineSettingsKey.diffContextLines)
            ?? DiffOptions.defaultContextLines
        let contextLines = DiffOptions.contextChoices.contains(storedContext)
            ? storedContext
            : DiffOptions.defaultContextLines

        let diffOptions = DiffOptions(
            contextLines: contextLines,
            showsEntireFile: false,
            ignoresWhitespace: persistence.bool(forKey: EngineSettingsKey.diffIgnoresWhitespace) ?? false
        )

        let rawInterval = persistence.integer(forKey: EngineSettingsKey.autoFetchInterval) ?? defaultAutoFetchInterval
        let interval = allowedAutoFetchIntervals.contains(rawInterval) ? rawInterval : defaultAutoFetchInterval

        let mergeMode = persistence.integer(forKey: EngineSettingsKey.defaultMergeDiffMode)
            .flatMap(MergeDiffMode.init(rawValue:)) ?? .firstParent

        var pushOptions = PushOptions()
        pushOptions.allTags = persistence.bool(forKey: EngineSettingsKey.pushAllTags) ?? false

        if persistence.bool(forKey: EngineSettingsKey.pushRecurseSubmodules) ?? false {
            let mode = persistence.string(forKey: EngineSettingsKey.pushSubmoduleMode) ?? ""
            pushOptions.submodules = SubmodulePushMode(rawValue: mode) ?? .onDemand
        }

        var mergeOptions = MergeOptions()
        mergeOptions.alwaysCreateCommit = persistence.bool(forKey: EngineSettingsKey.mergeAlwaysCreateCommit) ?? false
        mergeOptions.commit = mergeOptions.alwaysCreateCommit
            ? (persistence.bool(forKey: EngineSettingsKey.mergeAutoCommit) ?? true)
            : true
        mergeOptions.verifySignatures = persistence.bool(forKey: EngineSettingsKey.mergeVerifySignatures) ?? false

        let confirmations = Dictionary(
            uniqueKeysWithValues: ServerConfirmationKind.allCases.map { kind in
                (kind, persistence.bool(forKey: kind.key) ?? true)
            }
        )

        let rawStaleMonths = persistence.integer(forKey: EngineSettingsKey.staleBranchInterval)
            ?? defaultStaleBranchMonths
        let staleMonths = allowedStaleBranchMonths.contains(rawStaleMonths)
            ? rawStaleMonths
            : defaultStaleBranchMonths

        return Self(
            historyPageSize: pageSize,
            diffWarningKilobytes: diffThreshold,
            diffOptions: diffOptions,
            autoFetchInterval: interval,
            fetchesOnEnter: persistence.bool(forKey: EngineSettingsKey.fetchOnEnterRepository) ?? true,
            autoUpdatesSubmodules: persistence.bool(forKey: EngineSettingsKey.submoduleAlwaysUpdate) ?? false,
            defaultMergeDiffMode: mergeMode,
            autoReloadsRepository: persistence.bool(forKey: EngineSettingsKey.autoReloadRepository) ?? true,
            offersAutoStash: persistence.bool(forKey: EngineSettingsKey.offerAutoStash) ?? true,
            stashIncludesUntracked: persistence.bool(forKey: EngineSettingsKey.stashIncludeUntracked) ?? false,
            warnsEmptyCommit: persistence.bool(forKey: EngineSettingsKey.warnsEmptyCommit) ?? true,
            omitsPatchPrefixes: persistence.bool(forKey: EngineSettingsKey.omitsPatchPrefixes) ?? false,
            showsIgnoredFiles: persistence.bool(forKey: EngineSettingsKey.workingCopyShowIgnored) ?? false,
            showsAssumeUnchangedFiles: persistence.bool(forKey: EngineSettingsKey.workingCopyShowAssumeUnchanged)
                ?? false,
            showsOnlyConflictFiles: persistence.bool(forKey: EngineSettingsKey.workingCopyShowOnlyConflicts) ?? false,
            fetchAllRemotes: persistence.bool(forKey: EngineSettingsKey.fetchAllRemotes) ?? false,
            fetchPrune: persistence.bool(forKey: EngineSettingsKey.fetchPrune) ?? true,
            fetchSubmodules: persistence.bool(forKey: EngineSettingsKey.fetchSubmodules) ?? false,
            pullUseRebase: persistence.bool(forKey: EngineSettingsKey.pullUseRebase) ?? false,
            pullVerifySignatures: persistence.bool(forKey: EngineSettingsKey.pullVerifySignatures) ?? false,
            pushOptions: pushOptions,
            mergeOptions: mergeOptions,
            confirmations: confirmations,
            staleBranchMonths: staleMonths,
            warnsCommitComments: persistence.bool(forKey: EngineSettingsKey.commitWarnsComments) ?? true,
            stripsCommitComments: persistence.bool(forKey: EngineSettingsKey.commitStripsComments) ?? false,
            addsCommitSignOff: persistence.bool(forKey: EngineSettingsKey.commitSignOff) ?? false
        )
    }

    /// 检查某项确认提示是否处于启用状态。
    public func isConfirmationEnabled(_ kind: ServerConfirmationKind) -> Bool {
        confirmations[kind] ?? true
    }
}
