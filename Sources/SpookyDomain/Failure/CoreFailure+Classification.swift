import Foundation

// MARK: - Classification

extension CoreFailure {
    /// 将任意错误归类为语言无关的结构化分类结果。
    static func classify(_ error: any Error, remote: Bool, writing: Bool) -> CoreFailureClassification {
        if let convertible = error as? any CoreFailureConvertible {
            return convertible.coreFailureClassification(remote: remote, writing: writing)
        }

        switch error {
        case is RepositoryReadError:
            return CoreFailureClassification(kind: .output, reason: .parseFailure)

        case let status as StatusParseError:
            return CoreFailureClassification(kind: .output, reason: .parseFailure, diagnostic: status.record)

        case is ConflictResolutionError:
            return CoreFailureClassification(kind: .repository, reason: .workingCopy(.conflictVersion))

        case is CancellationError:
            return CoreFailureClassification(kind: .cancelled, reason: .cancelled)

        case let working as WorkingCopyError:
            return classify(working)

        case let rewrite as RewriteError:
            return classify(rewrite)

        case let submodule as SubmoduleError:
            return classify(submodule)

        case let undo as RepositoryUndoError:
            return classify(undo)

        case let host as HostOperationError:
            return classify(host, remote: remote)

        case let hosting as HostingError:
            return classify(hosting)

        case let keychain as KeychainError:
            return classify(keychain)

        case let accountStore as HostingAccountStoreError:
            return classify(accountStore)

        case let collection as StorageCollectionError:
            return classify(collection)

        case let association as PullRequestAssociationError:
            return classify(association)

        case let bookmark as BookmarkMutationError:
            return classify(bookmark)

        case let profile as UserProfileSaveError:
            return classify(profile)

        case let remoteError as RemoteConnectionError:
            return classify(remoteError, writing: writing)

        case let git as GitError:
            return classify(git, remote: remote)

        default:
            return CoreFailureClassification(
                kind: .environment,
                reason: .git(.commandFailed),
                diagnostic: String(describing: error)
            )
        }
    }

    /// 解析删除分支命令中的目标分支数量；识别不到 `--` 分隔符时按单个分支处理。
    public static func deletedBranchCount(in git: GitError?) -> Int {
        guard
            let arguments = git?.arguments,
            let separator = arguments.firstIndex(of: "--")
        else { return 1 }

        return max(1, arguments.count - separator - 1)
    }

    /// 归类 Git 命令错误，同时提取索引锁文件路径、被挡住的操作与删除分支数量。
    private static func classify(_ git: GitError, remote: Bool) -> CoreFailureClassification {
        let (kind, reason): (FailureKind, FailureReason) =
            switch git.category {
            case .pushRejected: (.git, .git(.pushRejected))
            case .authenticationFailed: (.git, .git(.authenticationFailed))
            case .remoteNotFound: (.git, .git(.remoteNotFound))
            case .connectionTimedOut: (.git, .git(.connectionTimedOut))
            case .connectionUnavailable: (.git, .git(.connectionUnavailable))
            case .noUpstream: (.git, .git(.noUpstream))
            case .branchNotMerged: (.git, .git(.unmergedBranches(count: deletedBranchCount(in: git), hasHelp: false)))
            case .localChanges: (.git, .git(.dirtyWorkingCopy(blockedOperation(of: git))))
            case .signingFailed: (.git, .git(.signingFailed))
            case .indexLocked: (.git, .git(.indexLocked(lockPath: indexLockPath(in: git))))
            case .commandFailed: (.git, .git(.commandFailed))
            case .launchFailed: (.environment, .git(.launchFailed))
            case .processIOFailed: (.environment, .git(.processIOFailed))
            case .lfsUnavailable: (.environment, .git(.lfsUnavailable(remote: remote)))
            case .notRepository: (.repository, .git(.notRepository))
            case .notWorkingTree: (.repository, .git(.notWorkingTree))
            case .pathUnavailable: (.repository, .git(.pathUnavailable))
            case .unsafeRepository: (.repository, .git(.unsafeRepository))
            case .cancelled: (.cancelled, .cancelled)
            case .outputLimitExceeded: (.output, .git(.outputLimitExceeded))
            }

        return CoreFailureClassification(kind: kind, reason: reason, output: git.result, diagnostic: git.diagnostic)
    }

    /// 从 `git` 标准错误中提取锁文件路径。
    private static func indexLockPath(in git: GitError) -> String? {
        let output = String(decoding: git.result.standardError, as: UTF8.self)
        return output.firstMatch(of: /Unable to create '(.+?)': File exists/).map { String($0.1) }
    }

    /// 识别被本地改动挡住的 Git 子命令。
    private static func blockedOperation(of git: GitError) -> BlockedOperation {
        switch git.command {
        case "merge": .merge
        case "rebase": .rebase
        case "checkout", "switch": .checkout
        default: .other
        }
    }

    /// 归类远端连接错误；写操作期间断线或协议中断统一归为写入中断。
    private static func classify(_ remote: RemoteConnectionError, writing: Bool) -> CoreFailureClassification {
        let interrupted = writing && [.unavailable, .protocolFailure].contains(remote.kind)
        let resolvedKind = interrupted ? .interruptedWrite : remote.kind

        let failureKind: FailureKind =
            switch resolvedKind {
            case .gitVersion:
                .version

            case .invalidHost, .absolutePathRequired, .pathUnavailable, .pathPermission, .diskAccess, .notWorkingTree:
                .repository

            case .statusFormat:
                .output

            case .gitUnavailable:
                .environment

            case .unknownHostKey, .changedHostKey, .authentication, .unavailable, .deployment,
                 .protocolFailure, .cancellationUnconfirmed, .interruptedWrite:
                .connection
            }

        return CoreFailureClassification(
            kind: failureKind,
            reason: .remote(resolvedKind),
            output: remote.result,
            diagnostic: remote.diagnostic,
            isRemoteFailure: true
        )
    }

    /// 归类补丁与工作区错误。
    private static func classify(_ working: WorkingCopyError) -> CoreFailureClassification {
        switch working {
        case .staleSnapshot:
            CoreFailureClassification(kind: .repository, reason: .workingCopy(.staleSnapshot))

        case .invalidSelection:
            CoreFailureClassification(kind: .repository, reason: .workingCopy(.invalidSelection))

        case .unsupportedFile:
            CoreFailureClassification(kind: .repository, reason: .workingCopy(.unsupportedFile))

        case .whitespaceMismatch:
            CoreFailureClassification(kind: .repository, reason: .workingCopy(.whitespaceMismatch))

        case .malformedDiff:
            CoreFailureClassification(kind: .output, reason: .parseFailure)
        }
    }

    /// 归类改写操作错误。
    private static func classify(_ rewrite: RewriteError) -> CoreFailureClassification {
        switch rewrite {
        case .sequenceChanged(let result):
            CoreFailureClassification(kind: .repository, reason: .rewrite(.sequenceChanged), output: result)

        case .mergeCommitsInRange:
            CoreFailureClassification(kind: .repository, reason: .rewrite(.mergeCommitsInRange))

        case .notInHead:
            CoreFailureClassification(kind: .repository, reason: .rewrite(.notInHead))

        case .rootCommit:
            CoreFailureClassification(kind: .repository, reason: .rewrite(.rootCommit))

        case .nothingToAutosquash:
            CoreFailureClassification(kind: .repository, reason: .rewrite(.nothingToAutosquash))

        case .invalidSelection:
            CoreFailureClassification(kind: .repository, reason: .rewrite(.invalidSelection))
        }
    }

    /// 归类子模块错误。
    private static func classify(_ submodule: SubmoduleError) -> CoreFailureClassification {
        let reason: SubmoduleFailureReason =
            switch submodule {
            case .gitDirectoryExists: .gitDirectoryExists
            case .localModifications: .localModifications
            case .nameInUse: .nameInUse
            case .missingRemoteURL: .missingRemoteURL
            }

        return CoreFailureClassification(kind: .repository, reason: .submodule(reason))
    }

    /// 归类撤销与重做错误。
    private static func classify(_ undo: RepositoryUndoError) -> CoreFailureClassification {
        let reason: UndoFailureReason =
            switch undo {
            case .repositoryChanged: .repositoryChanged
            case .untrackedFiles: .untrackedFiles
            case .hiddenChanges: .hiddenChanges
            case .operationInProgress: .operationInProgress
            case .unresolvedConflicts: .unresolvedConflicts
            case .trashedItemsUnavailable: .trashedItemsUnavailable
            }

        return CoreFailureClassification(kind: .repository, reason: .undo(reason))
    }

    /// 归类目标主机目录与环境错误。
    private static func classify(_ host: HostOperationError, remote _: Bool) -> CoreFailureClassification {
        switch host {
        case .absolutePathRequired:
            CoreFailureClassification(kind: .repository, reason: .machine(.hostAbsolutePathRequired))

        case .missingDirectory(let result):
            CoreFailureClassification(kind: .repository, reason: .machine(.hostMissingDirectory), output: result)

        case .notDirectory(let result):
            CoreFailureClassification(kind: .repository, reason: .machine(.hostNotDirectory), output: result)

        case .permissionDenied(let result):
            CoreFailureClassification(kind: .repository, reason: .machine(.hostPermissionDenied), output: result)

        case .diskAccessDenied(let result):
            CoreFailureClassification(kind: .repository, reason: .machine(.hostDiskAccessDenied), output: result)

        case .lfsUnavailable(let result):
            CoreFailureClassification(
                kind: .environment,
                reason: .machine(.hostLFSUnavailable),
                output: result
            )
        }
    }

    /// 归类托管服务接口错误。
    private static func classify(_ hosting: HostingError) -> CoreFailureClassification {
        switch hosting {
        case .unauthorized(let message):
            CoreFailureClassification(kind: .environment, reason: .hosting(.unauthorized), diagnostic: message)

        case .forbidden(let message):
            CoreFailureClassification(kind: .environment, reason: .hosting(.forbidden), diagnostic: message)

        case .rateLimited(let reset, let message):
            CoreFailureClassification(
                kind: .environment,
                reason: .hosting(.rateLimited(resetAt: reset)),
                diagnostic: message
            )

        case .notFound(let message):
            CoreFailureClassification(kind: .repository, reason: .hosting(.notFound), diagnostic: message)

        case .rejected(let status, let message):
            CoreFailureClassification(
                kind: .repository,
                reason: .hosting(.rejected),
                diagnostic: "HTTP \(status)\n" + message
            )

        case .mergeConflict(let message):
            CoreFailureClassification(kind: .repository, reason: .hosting(.mergeConflict), diagnostic: message)

        case .mergeFailed(let message):
            CoreFailureClassification(kind: .repository, reason: .hosting(.mergeFailed), diagnostic: message)

        case .server(let status, let message):
            CoreFailureClassification(
                kind: .environment,
                reason: .hosting(.server),
                diagnostic: "HTTP \(status)\n" + message
            )

        case .unreachable(let message):
            CoreFailureClassification(kind: .connection, reason: .hosting(.unreachable), diagnostic: message)

        case .untrustedCertificate(let message):
            CoreFailureClassification(kind: .connection, reason: .hosting(.certificate), diagnostic: message)

        case .incompatible(let message):
            CoreFailureClassification(kind: .version, reason: .hosting(.incompatible), diagnostic: message)

        case .authorizationExpired:
            CoreFailureClassification(kind: .cancelled, reason: .hosting(.authorizationExpired))

        case .authorizationDenied:
            CoreFailureClassification(kind: .cancelled, reason: .hosting(.authorizationDenied))

        case .differentUser(let username):
            CoreFailureClassification(kind: .repository, reason: .hosting(.differentUser), diagnostic: username)

        case .passwordRejected(let message):
            CoreFailureClassification(kind: .environment, reason: .hosting(.passwordRejected), diagnostic: message)

        case .clientCredentialsRequired(let message):
            CoreFailureClassification(
                kind: .environment,
                reason: .hosting(.clientCredentialsRequired),
                diagnostic: message
            )

        case .passwordGrantUnsupported(let message):
            CoreFailureClassification(kind: .version, reason: .hosting(.passwordGrantUnsupported), diagnostic: message)
        }
    }

    /// 归类系统凭据库错误。
    private static func classify(_ keychain: KeychainError) -> CoreFailureClassification {
        CoreFailureClassification(
            kind: .environment,
            reason: .hosting(.keychain),
            diagnostic: keychainDiagnostic(keychain)
        )
    }

    /// 归类托管账号持久化与凭据回滚错误：区分钥匙串失败与存储损坏 / 写入失败 / 凭据回滚失败。
    private static func classify(_ error: HostingAccountStoreError) -> CoreFailureClassification {
        switch error {
        case .secretStore(let keychain):
            classify(keychain)

        case .secretRollbackFailed(let keychain):
            CoreFailureClassification(
                kind: .environment,
                reason: .persistence(.secretRollbackFailed),
                diagnostic: keychainDiagnostic(keychain)
            )

        case .credentialCleanupFailed(let keychain):
            CoreFailureClassification(
                kind: .environment,
                reason: .persistence(.credentialCleanupFailed),
                diagnostic: keychainDiagnostic(keychain)
            )

        case .conflict:
            CoreFailureClassification(kind: .environment, reason: .persistence(.conflict))

        case .corruptedStorage:
            CoreFailureClassification(kind: .environment, reason: .persistence(.corruptedData))

        case .storageWriteFailed:
            CoreFailureClassification(kind: .environment, reason: .persistence(.writeFailed))
        }
    }

    /// 归类通用集合持久化错误。
    private static func classify(_ error: StorageCollectionError) -> CoreFailureClassification {
        switch error {
        case .corruptedData:
            CoreFailureClassification(kind: .environment, reason: .persistence(.corruptedData))

        case .conflict:
            CoreFailureClassification(kind: .environment, reason: .persistence(.conflict))

        case .writeFailed:
            CoreFailureClassification(kind: .environment, reason: .persistence(.writeFailed))
        }
    }

    /// 归类远端手动关联持久化与账号有效性错误。
    private static func classify(_ error: PullRequestAssociationError) -> CoreFailureClassification {
        switch error {
        case .corruptedData:
            CoreFailureClassification(kind: .environment, reason: .persistence(.corruptedData))

        case .staleBaseline, .replayConflict:
            CoreFailureClassification(kind: .environment, reason: .persistence(.conflict))

        case .invalidAccount:
            CoreFailureClassification(kind: .repository, reason: .persistence(.invalidAssociationAccount))

        case .writeFailed:
            CoreFailureClassification(kind: .environment, reason: .persistence(.writeFailed))
        }
    }

    /// 归类书签持久化与目标结构错误。
    private static func classify(_ error: BookmarkMutationError) -> CoreFailureClassification {
        switch error {
        case .corruptedData:
            CoreFailureClassification(kind: .environment, reason: .persistence(.corruptedData))

        case .invalidTarget:
            CoreFailureClassification(kind: .repository, reason: .persistence(.invalidBookmarkTarget))

        case .conflict:
            CoreFailureClassification(kind: .environment, reason: .persistence(.conflict))

        case .writeFailed:
            CoreFailureClassification(kind: .environment, reason: .persistence(.writeFailed))
        }
    }

    /// 归类身份档案存储错误。
    private static func classify(_ error: UserProfileSaveError) -> CoreFailureClassification {
        switch error {
        case .corruptedData:
            CoreFailureClassification(kind: .environment, reason: .persistence(.corruptedData))

        case .conflict:
            CoreFailureClassification(kind: .environment, reason: .persistence(.conflict))

        case .writeFailed:
            CoreFailureClassification(kind: .environment, reason: .persistence(.writeFailed))

        case .duplicateTitle, .duplicateIdentity:
            CoreFailureClassification(kind: .repository, reason: .persistence(.conflict))
        }
    }

    /// 提取钥匙串错误的可复制诊断文本。
    private static func keychainDiagnostic(_ keychain: KeychainError) -> String? {
        switch keychain {
        case .unsupportedItem:
            nil

        case .exit(let status):
            "security: exit status \(status)"
        }
    }
}
