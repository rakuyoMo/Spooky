import Foundation
import SpookyDomain

// MARK: - RepositorySyncError + CoreFailureConvertible

extension RepositorySyncError: CoreFailureConvertible {
    /// 归类发起同步前的仓库前提错误。
    public func coreFailureClassification(remote _: Bool, writing _: Bool) -> CoreFailureClassification {
        switch self {
        case .dirtyWorkingCopy(let rebase):
            CoreFailureClassification(
                kind: .repository,
                reason: .git(.dirtyWorkingCopy(rebase ? .rebase : .merge))
            )

        case .requiresBranch:
            CoreFailureClassification(kind: .repository, reason: .requiresBranch)

        case .missingRemote:
            CoreFailureClassification(kind: .repository, reason: .git(.remoteNotFound))

        case .missingUpstream:
            CoreFailureClassification(kind: .repository, reason: .git(.noUpstream))
        }
    }
}

// MARK: - StashError + CoreFailureConvertible

extension StashError: CoreFailureConvertible {
    /// 归类储藏与自动储藏失败。
    public func coreFailureClassification(remote _: Bool, writing _: Bool) -> CoreFailureClassification {
        switch self {
        case .noLocalChanges(let result):
            return CoreFailureClassification(kind: .repository, reason: .stash(.noLocalChanges), output: result)

        case .stashChanged:
            return CoreFailureClassification(kind: .repository, reason: .stash(.stashChanged))

        case .conflicts(let result):
            return CoreFailureClassification(kind: .git, reason: .stash(.conflicts), output: result)

        case .operationFailed(_, let underlying):
            let git = underlying as? GitError

            let nested = git == nil
                ? CoreFailure(error: underlying, opening: false, location: nil, writing: true)
                : nil

            return CoreFailureClassification(
                kind: .git,
                reason: .stash(.operationFailed(underlying: nested)),
                output: git?.result,
                diagnostic: git?.diagnostic
            )

        case .operationConflicts:
            return CoreFailureClassification(kind: .git, reason: .stash(.operationConflicts))

        case .reapplyFailed(_, let underlying):
            let git = underlying as? GitError

            let nested = git == nil
                ? CoreFailure(error: underlying, opening: false, location: nil, writing: true)
                : nil

            return CoreFailureClassification(
                kind: .git,
                reason: .stash(.reapplyFailed(underlying: nested)),
                output: git?.result,
                diagnostic: git?.diagnostic
            )
        }
    }
}

// MARK: - ReferenceError + CoreFailureConvertible

extension ReferenceError: CoreFailureConvertible {
    /// 归类分支、标签与远端引用管理错误。
    public func coreFailureClassification(remote _: Bool, writing _: Bool) -> CoreFailureClassification {
        switch self {
        case .invalidName(let name, let problem, let output):
            CoreFailureClassification(
                kind: .repository,
                reason: .reference(.invalidName(problem)),
                output: output,
                diagnostic: name
            )

        case .invalidRefspec(let refspec):
            CoreFailureClassification(kind: .repository, reason: .reference(.invalidRefspec), diagnostic: refspec)

        case .invalidURL(let url):
            CoreFailureClassification(kind: .repository, reason: .reference(.invalidURL), diagnostic: url)

        case .diverged(let branch, let upstream):
            CoreFailureClassification(
                kind: .repository,
                reason: .reference(.diverged),
                diagnostic: branch + " → " + upstream
            )

        case .currentBranch(let branch):
            CoreFailureClassification(kind: .repository, reason: .reference(.currentBranch), diagnostic: branch)

        case .remoteBranchExists(let branch, let remote):
            CoreFailureClassification(
                kind: .repository,
                reason: .reference(.remoteBranchExists),
                diagnostic: remote + "/" + branch
            )

        case .noWebAddress(let url):
            CoreFailureClassification(kind: .repository, reason: .reference(.noWebAddress), diagnostic: url)

        case .unmergedBranches(_, let error):
            CoreFailureClassification(
                kind: .git,
                reason: .git(.unmergedBranches(count: CoreFailure.deletedBranchCount(in: error), hasHelp: true)),
                output: error.result,
                diagnostic: error.diagnostic
            )

        case .createdBranchCheckoutFailed(_, let error):
            CoreFailureClassification(
                kind: .git,
                reason: .reference(.createdBranchCheckoutFailed),
                output: error.result,
                diagnostic: error.diagnostic
            )

        case .checkedOutInWorktree(let branch, let path):
            CoreFailureClassification(
                kind: .repository,
                reason: .reference(.checkedOutInWorktree),
                diagnostic: branch + " → " + path
            )

        case .trackingCheckoutFailed(_, _, let error):
            CoreFailureClassification(
                kind: .git,
                reason: .reference(.trackingCheckoutFailed),
                output: error.result,
                diagnostic: error.diagnostic
            )
        }
    }
}

// MARK: - RepositoryFileError + CoreFailureConvertible

extension RepositoryFileError: CoreFailureConvertible {
    /// 归类仓库文件访问错误。
    public func coreFailureClassification(remote _: Bool, writing _: Bool) -> CoreFailureClassification {
        switch self {
        case .unsupportedPath:
            CoreFailureClassification(kind: .repository, reason: .workingCopy(.unsupportedPath))

        case .tooLarge:
            CoreFailureClassification(kind: .output, reason: .workingCopy(.fileTooLarge))

        case .trashUnavailable:
            CoreFailureClassification(kind: .repository, reason: .workingCopy(.trashUnavailable))

        case .trashedItemsUnavailable:
            CoreFailureClassification(kind: .repository, reason: .workingCopy(.trashedItemsUnavailable))
        }
    }
}

// MARK: - WorkingCopyFileError + CoreFailureConvertible

extension WorkingCopyFileError: CoreFailureConvertible {
    /// 归类工作区文件移动与补丁应用错误。
    public func coreFailureClassification(remote _: Bool, writing _: Bool) -> CoreFailureClassification {
        switch self {
        case .patchPreimageMismatch(let paths):
            CoreFailureClassification(
                kind: .repository,
                reason: .workingCopy(.patchPreimageMismatch),
                diagnostic: paths.joined(separator: "\n")
            )

        case .destinationExists:
            CoreFailureClassification(kind: .repository, reason: .workingCopy(.destinationExists))
        }
    }
}

// MARK: - FileDeletionError + CoreFailureConvertible

extension FileDeletionError: CoreFailureConvertible {
    /// 归类删除未全部完成的错误，携带已移出路径与底层失败。
    public func coreFailureClassification(remote _: Bool, writing _: Bool) -> CoreFailureClassification {
        let nested = CoreFailure(error: underlying, opening: false, location: nil, writing: true)

        return CoreFailureClassification(
            kind: .repository,
            reason: .workingCopy(.fileDeletion(removedAll: removedAll, removedPaths: removed, underlying: nested))
        )
    }
}

// MARK: - RepositoryOpenError + CoreFailureConvertible

extension RepositoryOpenError: CoreFailureConvertible {
    /// 归类打开仓库前的环境与版本校验错误。
    public func coreFailureClassification(remote _: Bool, writing _: Bool) -> CoreFailureClassification {
        switch self {
        case .requiresLocalAbsolutePath:
            CoreFailureClassification(kind: .repository, reason: .git(.pathUnavailable))

        case .gitUnavailable(let path):
            CoreFailureClassification(
                kind: .environment,
                reason: .git(.gitProgramUnavailable),
                diagnostic: path
            )

        case .invalidGitVersion(let result), .unsupportedGitVersion(let result):
            CoreFailureClassification(kind: .version, reason: .git(.unsupportedGitVersion), output: result)

        case .invalidWorktreeResponse(let result):
            CoreFailureClassification(kind: .repository, reason: .git(.notWorkingTree), output: result)
        }
    }
}

// MARK: - LFSError + CoreFailureConvertible

extension LFSError: CoreFailureConvertible {
    /// 归类 Git LFS 错误。
    public func coreFailureClassification(remote: Bool, writing _: Bool) -> CoreFailureClassification {
        switch self {
        case .unavailable(let result):
            CoreFailureClassification(
                kind: .environment,
                reason: .git(.lfsUnavailable(remote: remote)),
                output: result
            )

        case .patternsRemain(let patterns):
            CoreFailureClassification(
                kind: .repository,
                reason: .machine(.lfsPatternsRemain),
                diagnostic: patterns.joined(separator: "\n")
            )
        }
    }
}

// MARK: - PullRequestCheckoutError + CoreFailureConvertible

extension PullRequestCheckoutError: CoreFailureConvertible {
    /// 归类检出拉取请求时的分支冲突错误。
    public func coreFailureClassification(remote _: Bool, writing _: Bool) -> CoreFailureClassification {
        switch self {
        case .branchMismatch(let name):
            CoreFailureClassification(
                kind: .repository,
                reason: .hosting(.pullRequestBranchMismatch),
                diagnostic: name
            )
        }
    }
}

// MARK: - PullRequestFetchError + CoreFailureConvertible

extension PullRequestFetchError: CoreFailureConvertible {
    /// 归类取回拉取请求源分支提交时的缺失错误。
    public func coreFailureClassification(remote _: Bool, writing _: Bool) -> CoreFailureClassification {
        switch self {
        case .headUnavailable(let reference):
            CoreFailureClassification(
                kind: .repository,
                reason: .hosting(.pullRequestHeadUnavailable),
                diagnostic: reference
            )
        }
    }
}

// MARK: - RevisionExportFailure + CoreFailureConvertible

extension RevisionExportFailure: CoreFailureConvertible {
    /// 归类导出部分条目失败的错误。
    public func coreFailureClassification(remote _: Bool, writing _: Bool) -> CoreFailureClassification {
        CoreFailureClassification(
            kind: .environment,
            reason: .machine(.partialExport),
            diagnostic: items.map { $0.path + ": " + $0.reason }.joined(separator: "\n")
        )
    }
}
