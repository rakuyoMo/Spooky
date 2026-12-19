import SpookyCoreBindings
import SpookyDomain

// MARK: - ReferenceError

/// 引用管理在执行写入前发现的问题，以及需要额外说明的 Git 失败。
public enum ReferenceError: Error, Sendable {
    /// 分支、标签或远端名不合法：为空、以 “-” 开头、含控制字符、含 “@{”，或与 HEAD、完整对象哈希混淆。
    ///
    /// 分支名的校验另带上不合法的原因，被 Git 拒绝时还带上 `check-ref-format` 的结果；标签与远端名两者都为 nil。
    case invalidName(String, problem: ReferenceNameProblem? = nil, output: GitCommandResult? = nil)

    /// refspec 不符合 Git 的规则。
    case invalidRefspec(String)

    /// 远端地址为空、以 “-” 开头或含控制字符。
    case invalidURL(String)

    /// 分支有上游没有的提交，只能合并或变基，不能快进。
    case diverged(branch: String, upstream: String)

    /// 当前分支随工作区一起更新，要用 Pull，不能直接快进。
    case currentBranch(String)

    /// 远端已有同名分支，重命名远端分支不能覆盖它。
    case remoteBranchExists(String, remote: String)

    /// 远端地址换算不出网页地址，如本机路径或不认识的协议。
    case noWebAddress(String)

    /// 普通删除时部分分支未完全合并；带上这些分支的完整引用名与 Git 原文，供强制删除。
    case unmergedBranches([String], GitError)

    /// 新分支已经建好，随后的检出被 Git 拒绝；带上新分支的短名与检出的 Git 原文。
    case createdBranchCheckoutFailed(String, GitError)

    /// 本地分支已在别的工作树检出，检出之前发现，没有写入任何东西；带上分支的短名与那个工作树的路径。
    case checkedOutInWorktree(String, path: String)

    /// 本地分支的上游已经设好，随后的检出被 Git 拒绝；带上分支的短名、上游的完整引用名与检出的 Git 原文。
    case trackingCheckoutFailed(String, upstream: String, GitError)

    /// 以脱敏后的远端地址生成无法打开网页的诊断。
    package static func noWebAddress(remoteAddress: String) -> Self {
        // swiftformat:disable:next acronyms
        .noWebAddress(gitRedactUrlPasswordsInArg(argument: remoteAddress))
    }
}
