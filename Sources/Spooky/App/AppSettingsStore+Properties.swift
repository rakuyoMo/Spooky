import Foundation
import SpookyDomain
import SpookyServices

// MARK: - Core Engine Settings Properties

extension AppSettingsStore {
    /// 大 Diff 警告阈值（KiB）。
    var diffWarningKilobytes: Int {
        get {
            _ = revision
            return current.diffWarningKilobytes
        }
        set {
            settings.setInteger(newValue, forKey: EngineSettingsKey.diffWarningKilobytes)
            syncSnapshot()
        }
    }

    /// 历史分页每次读取的提交数。
    var historyPageSize: Int {
        get {
            _ = revision
            return current.historyPageSize
        }
        set {
            settings.setInteger(newValue, forKey: EngineSettingsKey.historyPageSize)
            syncSnapshot()
        }
    }

    /// 自动获取间隔（秒），`0` 表示仅手动获取。
    var autoFetchInterval: Int {
        get {
            _ = revision
            return current.autoFetchInterval
        }
        set {
            settings.setAutoFetchInterval(newValue)
            syncSnapshot()
        }
    }

    /// 进入仓库视图时是否立即获取。
    var fetchesOnEnter: Bool {
        get {
            _ = revision
            return current.fetchesOnEnter
        }
        set {
            settings.setFetchesOnEnter(newValue)
            syncSnapshot()
        }
    }

    /// 被本地改动挡住时是否询问自动储藏。
    var offersAutoStash: Bool {
        get {
            _ = revision
            return current.offersAutoStash
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.offerAutoStash)
            syncSnapshot()
        }
    }

    /// 检出、拉取或合并后是否自动更新子模块。
    var alwaysUpdateSubmodules: Bool {
        get {
            _ = revision
            return current.autoUpdatesSubmodules
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.submoduleAlwaysUpdate)
            syncSnapshot()
        }
    }

    /// 默认合并提交 Diff 模式的原始值。
    var defaultMergeDiffModeRaw: Int {
        get {
            _ = revision
            return current.defaultMergeDiffMode.rawValue
        }
        set {
            settings.setInteger(newValue, forKey: EngineSettingsKey.defaultMergeDiffMode)
            syncSnapshot()
        }
    }

    /// 本机文件监听与服务器轮询是否自动刷新仓库。
    var autoReloadsRepository: Bool {
        get {
            _ = revision
            return current.autoReloadsRepository
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.autoReloadRepository)
            syncSnapshot()
        }
    }

    /// 全局 Diff 是否忽略空白变化。
    var diffIgnoresWhitespace: Bool {
        get {
            _ = revision
            return current.diffOptions.ignoresWhitespace
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.diffIgnoresWhitespace)
            syncSnapshot()
        }
    }

    /// 全局 Diff 上下文行数。
    var diffContextLines: Int {
        get {
            _ = revision
            return current.diffOptions.contextLines
        }
        set {
            settings.setInteger(newValue, forKey: EngineSettingsKey.diffContextLines)
            syncSnapshot()
        }
    }

    /// 储藏时是否包含未跟踪文件。
    var stashIncludesUntracked: Bool {
        get {
            _ = revision
            return current.stashIncludesUntracked
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.stashIncludeUntracked)
            syncSnapshot()
        }
    }

    /// 提交空变更前是否警告。
    var warnsEmptyCommit: Bool {
        get {
            _ = revision
            return current.warnsEmptyCommit
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.warnsEmptyCommit)
            syncSnapshot()
        }
    }

    /// 导出补丁时是否省略路径前缀。
    var omitsPatchPrefixes: Bool {
        get {
            _ = revision
            return current.omitsPatchPrefixes
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.omitsPatchPrefixes)
            syncSnapshot()
        }
    }

    /// 工作区列表是否显示忽略文件。
    var showsIgnoredFiles: Bool {
        get {
            _ = revision
            return current.showsIgnoredFiles
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.workingCopyShowIgnored)
            syncSnapshot()
        }
    }

    /// 工作区列表是否显示 assume-unchanged 文件。
    var showsAssumeUnchangedFiles: Bool {
        get {
            _ = revision
            return current.showsAssumeUnchangedFiles
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.workingCopyShowAssumeUnchanged)
            syncSnapshot()
        }
    }

    /// 工作区列表是否仅显示冲突文件。
    var showsOnlyConflictFiles: Bool {
        get {
            _ = revision
            return current.showsOnlyConflictFiles
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.workingCopyShowOnlyConflicts)
            syncSnapshot()
        }
    }

    /// 获取对话框是否默认获取全部远端。
    var fetchAllRemotes: Bool {
        get {
            _ = revision
            return current.fetchAllRemotes
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.fetchAllRemotes)
            syncSnapshot()
        }
    }

    /// 获取时是否清理已删除远端跟踪分支。
    var fetchPrune: Bool {
        get {
            _ = revision
            return current.fetchPrune
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.fetchPrune)
            syncSnapshot()
        }
    }

    /// 获取时是否递归获取子模块。
    var fetchSubmodules: Bool {
        get {
            _ = revision
            return current.fetchSubmodules
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.fetchSubmodules)
            syncSnapshot()
        }
    }

    /// 拉取时是否以变基代替合并。
    var pullUseRebase: Bool {
        get {
            _ = revision
            return current.pullUseRebase
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.pullUseRebase)
            syncSnapshot()
        }
    }

    /// 拉取时是否校验提交签名。
    var pullVerifySignatures: Bool {
        get {
            _ = revision
            return current.pullVerifySignatures
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.pullVerifySignatures)
            syncSnapshot()
        }
    }

    /// 推送时是否推送全部标签。
    var pushAllTags: Bool {
        get {
            _ = revision
            return current.pushOptions.allTags
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.pushAllTags)
            syncSnapshot()
        }
    }

    /// 推送时是否递归处理子模块。
    var pushRecurseSubmodules: Bool {
        get {
            _ = revision
            return current.pushOptions.submodules != nil
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.pushRecurseSubmodules)
            syncSnapshot()
        }
    }

    /// 推送子模块递归模式的原始值。
    var pushSubmoduleModeRaw: String {
        get {
            _ = revision
            return persistence.string(forKey: EngineSettingsKey.pushSubmoduleMode)
                ?? SubmodulePushMode.onDemand.rawValue
        }
        set {
            let previous = persistence.string(forKey: EngineSettingsKey.pushSubmoduleMode)
                ?? SubmodulePushMode.onDemand.rawValue
            let before = revision

            settings.setString(newValue, forKey: EngineSettingsKey.pushSubmoduleMode)
            syncSnapshot()

            if newValue != previous, revision == before {
                bumpRevision()
            }
        }
    }

    /// 合并时是否始终生成合并提交。
    var mergeAlwaysCreateCommit: Bool {
        get {
            _ = revision
            return current.mergeOptions.alwaysCreateCommit
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.mergeAlwaysCreateCommit)
            syncSnapshot()
        }
    }

    /// 合并时是否自动提交。
    var mergeAutoCommit: Bool {
        get {
            _ = revision
            return current.mergeOptions.commit
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.mergeAutoCommit)
            syncSnapshot()
        }
    }

    /// 合并时是否校验提交签名。
    var mergeVerifySignatures: Bool {
        get {
            _ = revision
            return current.mergeOptions.verifySignatures
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.mergeVerifySignatures)
            syncSnapshot()
        }
    }

    /// 判定陈旧分支的月数阈值。
    var staleBranchMonths: Int {
        get {
            _ = revision
            return current.staleBranchMonths
        }
        set {
            settings.setInteger(newValue, forKey: EngineSettingsKey.staleBranchInterval)
            syncSnapshot()
        }
    }

    /// 提交信息含注释行时是否弹窗提示。
    var warnsCommitComments: Bool {
        get {
            _ = revision
            return current.warnsCommitComments
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.commitWarnsComments)
            syncSnapshot()
        }
    }

    /// 提交信息含注释行时是否直接删去。
    var stripsCommitComments: Bool {
        get {
            _ = revision
            return current.stripsCommitComments
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.commitStripsComments)
            syncSnapshot()
        }
    }

    /// 提交时是否自动追加 Signed-off-by 尾注。
    var addsCommitSignOff: Bool {
        get {
            _ = revision
            return current.addsCommitSignOff
        }
        set {
            settings.setBool(newValue, forKey: EngineSettingsKey.commitSignOff)
            syncSnapshot()
        }
    }
}

// MARK: - Persistence-Backed Cross-Platform View Preferences

extension AppSettingsStore {
    /// 变更集自动展开文件数阈值。
    var historyAutoExpand: Int {
        get {
            _ = revision
            return persistence.integer(forKey: "historyAutoExpand") ?? 0
        }
        set {
            persistence.set(newValue, forKey: "historyAutoExpand")
            bumpRevision()
        }
    }

    /// 历史列表是否开启与基准分支比较。
    var historyComparesBranches: Bool {
        get {
            _ = revision
            return persistence.bool(forKey: RepositoryHistoryState.comparesBranchesKey) ?? false
        }
        set {
            persistence.set(newValue, forKey: RepositoryHistoryState.comparesBranchesKey)
            bumpRevision()
        }
    }

    /// 历史列表是否显示提交图。
    var historyShowGraph: Bool {
        get {
            _ = revision
            return persistence.bool(forKey: HistoryViewSettings.showGraphKey) ?? true
        }
        set {
            persistence.set(newValue, forKey: HistoryViewSettings.showGraphKey)
            bumpRevision()
        }
    }

    /// 历史列表是否使用小号行。
    var historySmallRows: Bool {
        get {
            _ = revision
            return persistence.bool(forKey: HistoryViewSettings.smallRowsKey) ?? false
        }
        set {
            persistence.set(newValue, forKey: HistoryViewSettings.smallRowsKey)
            bumpRevision()
        }
    }

    /// 历史列表是否仅显示第一父提交。
    var historyShowFirstParentOnly: Bool {
        get {
            _ = revision
            return persistence.bool(forKey: HistoryViewSettings.firstParentKey) ?? false
        }
        set {
            persistence.set(newValue, forKey: HistoryViewSettings.firstParentKey)
            bumpRevision()
        }
    }

    /// 历史列表是否按拓扑序排序。
    var historySortByTopoOrder: Bool {
        get {
            _ = revision
            return persistence.bool(forKey: HistoryViewSettings.topoOrderKey) ?? false
        }
        set {
            persistence.set(newValue, forKey: HistoryViewSettings.topoOrderKey)
            bumpRevision()
        }
    }

    /// 历史列表是否按日期排序。
    var historySortByDate: Bool {
        get {
            _ = revision
            return persistence.bool(forKey: HistoryViewSettings.dateOrderKey) ?? true
        }
        set {
            persistence.set(newValue, forKey: HistoryViewSettings.dateOrderKey)
            bumpRevision()
        }
    }

    /// 历史列表日期分组方式的原始值。
    var historyGroupingRaw: Int {
        get {
            _ = revision
            return persistence.integer(forKey: HistoryViewSettings.groupingKey) ?? HistoryGrouping.month.rawValue
        }
        set {
            persistence.set(newValue, forKey: HistoryViewSettings.groupingKey)
            bumpRevision()
        }
    }

    /// 工作区双击文件时的默认动作。
    var workingCopyDoubleClickAction: WorkingCopyPreferences.DoubleClickAction {
        get {
            _ = revision
            let raw = persistence.string(forKey: WorkingCopyPreferences.doubleClickAction)
            return raw.flatMap(WorkingCopyPreferences.DoubleClickAction.init(rawValue:)) ?? .openFile
        }
        set {
            persistence.set(newValue.rawValue, forKey: WorkingCopyPreferences.doubleClickAction)
            bumpRevision()
        }
    }

    /// 双击子模块条目时是否在 Spooky 中打开。
    var workingCopyDoubleClickOpensSubmodules: Bool {
        get {
            _ = revision
            return persistence.bool(forKey: WorkingCopyPreferences.doubleClickOpensSubmodules) ?? true
        }
        set {
            persistence.set(newValue, forKey: WorkingCopyPreferences.doubleClickOpensSubmodules)
            bumpRevision()
        }
    }

    /// 多个文件时是否使用外部比较工具比较目录。
    var diffToolCompareDirectory: Bool {
        get {
            _ = revision
            return persistence.bool(forKey: ExternalTool.compareDirectoryKey) ?? true
        }
        set {
            persistence.set(newValue, forKey: ExternalTool.compareDirectoryKey)
            bumpRevision()
        }
    }

    /// 外部合并工具写回结果时是否保留冲突备份文件。
    var keepMergeBackups: Bool {
        get {
            _ = revision
            return persistence.bool(forKey: ExternalTool.keepBackupsKey) ?? false
        }
        set {
            persistence.set(newValue, forKey: ExternalTool.keepBackupsKey)
            bumpRevision()
        }
    }

    /// 仓库管理列表是否展示仓库的工作树。
    var showsWorktreesInRepositoryList: Bool {
        get {
            _ = revision
            return RepositoryManagerPreferences.showsWorktrees(in: persistence)
        }
        set {
            persistence.set(newValue, forKey: RepositoryManagerPreferences.showsWorktreesKey)
            bumpRevision()
        }
    }

    /// 仓库管理列表是否在服务器仓库名称前展示主机别名。
    var showsHostAliasesInRepositoryList: Bool {
        get {
            _ = revision
            return RepositoryManagerPreferences.showsHostAliases(in: persistence)
        }
        set {
            persistence.set(newValue, forKey: RepositoryManagerPreferences.showsHostAliasesKey)
            bumpRevision()
        }
    }
}
