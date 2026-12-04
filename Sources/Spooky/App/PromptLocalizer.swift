import Foundation
import SpookyDomain

// MARK: - ConfirmationText

/// 确认对话框渲染后的本地化文案组合。
struct ConfirmationText: Equatable {
    /// 标题（名词短语）。
    let title: String

    /// 影响范围说明。
    let message: String

    /// 主按钮文案。
    let submitTitle: String
}

// MARK: - PromptLocalizer

/// 表现层结构化提示渲染器：将核心层发出的确认请求、挂载失败、Finder 提示与工作树校验结果映射为当前语言文案。
enum PromptLocalizer {
    /// 渲染结构化确认请求的标题、说明与主按钮文案。
    static func confirmation(for prompt: ConfirmationPrompt) -> ConfirmationText {
        switch prompt {
        case .publishSVN(let url, let count):
            return ConfirmationText(
                title: AppLocalization.text("svn.publish"),
                message: AppLocalization.text("svn.confirm", url, count),
                submitTitle: AppLocalization.text("svn.publish")
            )

        case .removeLFSPattern(let pattern):
            return ConfirmationText(
                title: AppLocalization.text("lfs.remove.title"),
                message: AppLocalization.text("lfs.remove.message", pattern),
                submitTitle: AppLocalization.text("lfs.remove")
            )

        case .deleteStashes(let firstTitle, let count):
            let single = count == 1
            let title = AppLocalization.text(single ? "stash.delete" : "stash.deleteStashes")
            let message = single
                ? AppLocalization.text("stash.delete.confirm", firstTitle)
                : AppLocalization.text("stash.deleteStashes.confirm", count)

            return ConfirmationText(title: title, message: message, submitTitle: title)

        case .unsetRemotePushURL:
            return ConfirmationText(
                title: AppLocalization.text("remote.pushURL.unset"),
                message: AppLocalization.text("remote.pushURL.unset.confirm"),
                submitTitle: AppLocalization.text("remote.pushURL.unset.submit")
            )

        case .deleteRemoteRefspec(let refspec, let push):
            return ConfirmationText(
                title: AppLocalization.text(push ? "remote.refspec.deletePush" : "remote.refspec.deleteFetch"),
                message: AppLocalization.text("remote.refspec.delete.confirm", refspec),
                submitTitle: AppLocalization.text("remote.action.delete")
            )

        case .trackExistingBranch(let branch, let upstream):
            return ConfirmationText(
                title: AppLocalization.text("branch.trackExisting.title"),
                message: AppLocalization.text("branch.trackExisting.message", branch, upstream),
                submitTitle: AppLocalization.text("action.continue")
            )

        case .restoreReflog(let branch, let shortID, let location):
            return ConfirmationText(
                title: AppLocalization.text("reflog.restore.title"),
                message: AppLocalization.text("reflog.restore.message", branch, shortID, location.displayPath),
                submitTitle: AppLocalization.text("reflog.restore.submit")
            )

        case .discardChanges, .discardSelection, .deleteRemoteFiles, .overwriteExportedFiles, .restoreFiles:
            return fileConfirmation(for: prompt)

        case .applyProfile(let hasSigningKey, let location):
            let keys = hasSigningKey
                ? "user.name, user.email, user.signingkey, gpg.format"
                : "user.name, user.email"
            let message = location.host == nil
                ? AppLocalization.text("profiles.apply.local", keys, location.displayPath)
                : AppLocalization.text("profiles.apply.remote", keys, location.displayPath)

            return ConfirmationText(
                title: AppLocalization.text("profiles.apply"),
                message: message,
                submitTitle: AppLocalization.text("profiles.apply.submit")
            )

        case .setGlobalUser(let host):
            let message = host.map { AppLocalization.text("quickActions.setGlobalUser.remote", $0) }
                ?? AppLocalization.text("quickActions.setGlobalUser.local")

            return ConfirmationText(
                title: AppLocalization.text("quickActions.setGlobalUser"),
                message: message,
                submitTitle: AppLocalization.text("quickActions.setGlobalUser.submit")
            )

        case .slowHistoryLookup(let shortID, let threshold):
            return ConfirmationText(
                title: AppLocalization.text("history.reveal.slow"),
                message: AppLocalization.text("history.reveal.slow.message", shortID, threshold),
                submitTitle: AppLocalization.text("history.reveal.slow.submit")
            )
        }
    }

    /// 渲染服务器仓库本机位置挂载或核对失败的原因文案。
    static func localLocationFailure(_ reason: LocalLocationFailureReason) -> String {
        switch reason {
        case .smb(_, let description):
            description

        case .sshfs(let status, let standardError):
            standardError.isEmpty
                ? AppLocalization.text("localLocation.sshfsFailed", Int(status))
                : standardError

        case .launch(let description):
            description

        case .notInShare:
            AppLocalization.text("localLocation.notInShare")

        case .folderRejected(let abbreviatedPath, let repositoryDisplayPath):
            AppLocalization.text("repositorySettings.localFolder.rejected.message", abbreviatedPath, repositoryDisplayPath)

        case .raw(let text):
            text
        }
    }

    /// 渲染无法在 Finder 中显示服务器仓库或工作树的提示文案。
    static func revealFinderIssue(_ issue: RevealFinderIssue) -> String {
        switch issue {
        case .folderMissing(let abbreviatedPath):
            AppLocalization.text("action.revealFinder.folderMissing", abbreviatedPath)

        case .failed(let reason):
            localLocationFailure(reason)

        case .notMounted(let displayPath):
            AppLocalization.text("action.revealFinder.notMounted", displayPath)

        case .notConnected(let host):
            AppLocalization.text("action.revealFinder.notConnected", host)
        }
    }

    /// 渲染修复工作树前的目录校验失败提示。
    static func worktreeRepairIssue(_ issue: WorktreeRepairIssue) -> String {
        switch issue {
        case .notNeeded: AppLocalization.text("worktree.repair.notNeeded")
        case .directoryMissing: AppLocalization.text("worktree.repair.missingFolder")
        case .gitFileMissing: AppLocalization.text("worktree.repair.noGitFile")
        case .gitFileUnreadable: AppLocalization.text("worktree.repair.unreadableGitFile")
        case .otherRepository: AppLocalization.text("worktree.repair.otherRepository")
        case .invalid: AppLocalization.text("worktree.repair.invalid")
        }
    }

    /// 渲染丢弃文件改动的确认说明。
    static func discardMessage(
        paths: [String],
        in repository: RepositoryLocation,
        removal: FileRemoval
    ) -> String {
        let keys: (single: String, multiple: String) =
            switch (repository.host, removal) {
            case (nil, _):
                ("working.discard.message.single", "working.discard.message")

            case (_, .trash):
                ("working.discard.remote.single", "working.discard.remote")

            default:
                ("working.discard.remotePermanent.single", "working.discard.remotePermanent")
            }

        guard paths.count == 1, let first = paths.first else {
            return AppLocalization.text(keys.multiple, paths.count, repository.displayPath)
        }

        return AppLocalization.text(
            keys.single,
            WorkingCopyFileList.fileName(of: first),
            repository.displayPath
        )
    }

    /// 渲染多文件操作的影响范围说明。
    static func scopeDescription(_ paths: [String]) -> String {
        guard paths.count > 1 else {
            return AppLocalization.text("files.scope.single", paths.first ?? "")
        }

        let listed = paths.prefix(10)
        let names = listed.joined(separator: "\n") + (paths.count > listed.count ? "\n…" : "")

        return AppLocalization.text("files.scope.multiple", paths.count, names)
    }

    /// 渲染涉及工作区或导出文件改动的确认提示。
    private static func fileConfirmation(for prompt: ConfirmationPrompt) -> ConfirmationText {
        switch prompt {
        case .discardChanges(let all, let paths, let location, let removal):
            return ConfirmationText(
                title: AppLocalization.text(all ? "working.discardAll.title" : "working.discard.title"),
                message: discardMessage(paths: paths, in: location, removal: removal),
                submitTitle: AppLocalization.text(all ? "working.discardAll.submit" : "working.discard")
            )

        case .discardSelection(let location):
            let message = location.host == nil
                ? AppLocalization.text("working.discard.selection")
                : AppLocalization.text("working.discard.remoteLines", location.displayPath)

            return ConfirmationText(
                title: AppLocalization.text("working.discardContent.title"),
                message: message,
                submitTitle: AppLocalization.text("working.discard")
            )

        case .deleteRemoteFiles(let paths, let location):
            return ConfirmationText(
                title: AppLocalization.text("files.delete.title"),
                message: AppLocalization.text("files.delete.remote", scopeDescription(paths), location.displayPath),
                submitTitle: AppLocalization.text("files.delete")
            )

        case .overwriteExportedFiles(let first, let count, let folderName):
            let message = count == 1
                ? AppLocalization.text("export.exists.one", first, folderName)
                : AppLocalization.text("export.exists", count, folderName)

            return ConfirmationText(
                title: AppLocalization.text("export.exists.title"),
                message: message,
                submitTitle: AppLocalization.text("export.overwrite")
            )

        case .restoreFiles(let paths, let shortRevision, let location):
            return ConfirmationText(
                title: AppLocalization.text("fileHistory.restoreTitle"),
                message: restoreMessage(paths: paths, shortRevision: shortRevision, location: location),
                submitTitle: AppLocalization.text("fileHistory.restore.submit")
            )

        default:
            return ConfirmationText(title: "", message: "", submitTitle: "")
        }
    }

    /// 渲染单文件或多文件恢复到指定版本的说明。
    private static func restoreMessage(
        paths: [String],
        shortRevision: String,
        location: RepositoryLocation
    ) -> String {
        if paths.count == 1, let first = paths.first {
            return AppLocalization.text(
                location.host == nil ? "fileHistory.restore.message" : "fileHistory.restore.remote",
                first,
                shortRevision,
                location.displayPath
            )
        }

        return AppLocalization.text(
            location.host == nil ? "tree.restore.message" : "tree.restore.remote",
            paths.count,
            shortRevision,
            location.displayPath
        )
    }
}

// MARK: - ConfirmationRequest UI

extension ConfirmationRequest {
    /// 渲染后的对话框标题。
    var title: String {
        PromptLocalizer.confirmation(for: prompt).title
    }

    /// 渲染后的影响范围说明。
    var message: String {
        PromptLocalizer.confirmation(for: prompt).message
    }

    /// 渲染后的主按钮标题。
    var submitTitle: String {
        PromptLocalizer.confirmation(for: prompt).submitTitle
    }
}

// MARK: - ServerConfirmation UI

extension ServerConfirmationKind {
    /// Settings → General 里这一项的文案键。
    var titleKey: String {
        switch self {
        case .discardChunks: "settings.warnDiscardingChunks"
        case .discardChanges: "settings.warnDiscardingOnServer"
        case .deletePermanently: "settings.warnDeletingOnServer"
        case .restoreFiles: "settings.warnRestoringOnServer"
        }
    }

    /// macOS 表现层快捷读写确认开关（底层沿用现有偏好键）。
    var isEnabled: Bool {
        get { UserDefaults.standard.object(forKey: key) as? Bool ?? true }
        nonmutating set { UserDefaults.standard.set(newValue, forKey: key) }
    }
}
