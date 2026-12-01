import Foundation
import SpookyDomain

// MARK: - RepositorySyncError

/// 发起同步前的仓库条件错误，不伪造 Git 输出。
public enum RepositorySyncError: Error, Sendable, Equatable {
    /// 合并、变基、拉取与同步必须从干净工作区开始；合并与拉取只看已跟踪的文件，未跟踪的文件不算。
    ///
    /// - Parameter rebase: 被挡住的是变基（包括用变基的拉取与同步），否则是合并。
    case dirtyWorkingCopy(rebase: Bool)

    /// 当前操作需要已出生且附着的本地分支。
    case requiresBranch

    /// 选择的远端已不存在。
    case missingRemote

    /// 不弹对话框的快速操作以跟踪分支为对象，分支没有跟踪分支时无法执行。
    case missingUpstream
}

// MARK: - RemoteReferenceUpdate

/// Fetch / Push porcelain 的引用更新结果，原始输出仍留在命令结果中。
public struct RemoteReferenceUpdate: Sendable, Equatable {
    /// Git 协议中的状态标志。
    public let flag: Character

    /// 更新的完整目标引用。
    public let reference: String

    /// Fetch 前的对象标识。
    public let oldObject: String?

    /// Fetch 后的对象标识。
    public let newObject: String?

    /// Push 的源引用。
    public let source: String?

    /// Push 的结果说明原文。
    public let summary: String?

    /// Fetch 的每一行都是一条结果，有一行不合格式就算解析失败。
    static func parseFetch(_ data: Data) throws -> [Self] {
        try String(decoding: data, as: UTF8.self)
            .split(separator: "\n")
            .map { line in
                guard let update = Self(fetchLine: line) else {
                    throw RepositoryReadError.malformedOutput("fetch --porcelain")
                }

                return update
            }
    }

    /// Push 的 tab 字段与 Fetch 独立解析，不把 stderr 进度混入协议。
    static func parsePush(_ data: Data) throws -> [Self] {
        var updates: [Self] = []

        for line in String(decoding: data, as: UTF8.self).split(separator: "\n") {
            if line.hasPrefix("To ") || line == "Done" || line.hasPrefix("branch '") {
                continue
            }

            let fields = line.split(separator: "\t", maxSplits: 2, omittingEmptySubsequences: false)

            guard
                fields.count == 3,
                fields[0].count == 1,
                let flag = fields[0].first,
                " *+-=!".contains(flag)
            else {
                throw RepositoryReadError.malformedOutput("push --porcelain")
            }

            let refs = fields[1].split(separator: ":", maxSplits: 1, omittingEmptySubsequences: false)

            guard refs.count == 2, !refs[1].isEmpty else {
                throw RepositoryReadError.malformedOutput("push --porcelain")
            }

            updates.append(
                Self(
                    flag: flag,
                    reference: String(refs[1]),
                    oldObject: nil,
                    newObject: nil,
                    source: String(refs[0]),
                    summary: String(fields[2])
                )
            )
        }

        return updates
    }
}

// MARK: - Fetch Line

extension RemoteReferenceUpdate {
    /// 解析 `fetch --porcelain` 的一行结果：标志与一个空格，后面是空格分隔的旧对象、新对象与本地引用，标志本身可能是空格；
    /// 不合这个格式时为 nil。
    ///
    /// 写入 `FETCH_HEAD` 的那一行没有旧对象，Git 把它写成全 0。
    public init?(fetchLine line: some StringProtocol) {
        guard
            line.count > 2,
            let flag = line.first,
            " *+-=!t".contains(flag),
            line.dropFirst().first == " "
        else {
            return nil
        }

        let fields = line.dropFirst(2).split(separator: " ", omittingEmptySubsequences: false)

        guard
            fields.count == 3,
            GitObjectID.isValid(String(fields[0])),
            GitObjectID.isValid(String(fields[1])),
            !fields[2].isEmpty
        else {
            return nil
        }

        self.init(
            flag: flag,
            reference: String(fields[2]),
            oldObject: String(fields[0]),
            newObject: String(fields[1]),
            source: nil,
            summary: nil
        )
    }
}

// MARK: - MergePreview

/// 合并预览以退出状态判定，检查失败保留原始诊断。
public enum MergePreview: Sendable, Equatable {
    /// 目标已是 HEAD 的祖先。
    case unchanged

    /// Git 预览没有冲突。
    case clean

    /// Git 预览发现冲突，路径按 NUL 读取。
    case conflicts([String])

    /// 当前环境无法计算预览，不能当作可干净合并。
    case unavailable(String)
}

// MARK: - MergeOutcome

/// 合并的结果：Git 完成了合并，或停在待解决的冲突上。
public enum MergeOutcome: Sendable, Equatable {
    /// 合并完成；不提交的合并与压缩合并停在提交之前，同样算完成。
    case merged

    /// 合并停在待解决的冲突上，由工作区里的横幅接着收尾。
    case conflicts
}

// MARK: - MergeOptions

/// 合并对话框的显式选项，不依赖用户的 merge.ff 等全局默认。
public struct MergeOptions: Sendable {
    /// 把改动放入暂存区，随后由提交区创建压缩提交。
    public var squash = false

    /// 即使能够快进也创建合并提交。
    public var alwaysCreateCommit = false

    /// 非快进合并完成后立即提交。
    public var commit = true

    /// 要求目标提交有可信签名。
    public var verifySignatures = false

    /// 用户明确要求跳过相关钩子。
    public var skipHooks = false

    /// 默认允许快进，普通合并自动提交。
    public init() { }
}

// MARK: - SubmodulePushMode

/// 推送时对子模块的处理，对应 `push --recurse-submodules` 的两种取值。
public enum SubmodulePushMode: String, Sendable, CaseIterable {
    /// 先推送子模块里远端还没有的提交。
    case onDemand = "on-demand"

    /// 推送前确认子模块引用的提交都已在远端，否则拒绝推送。
    case check
}

// MARK: - PushOptions

/// 推送对话框的附带选项；默认不推标签、不处理子模块、照常运行钩子。
public struct PushOptions: Sendable, Equatable {
    /// 在本次 refspec 之外推送全部标签。
    public var allTags = false

    /// 递归处理子模块的方式；nil 表示不处理子模块。
    public var submodules: SubmodulePushMode? = nil

    /// 用户明确要求跳过 pre-push 钩子。
    public var skipHooks = false

    /// 默认的推送选项。
    public init() { }
}

// MARK: - RepositorySync

/// 获取、拉取、推送与合并在统一仓库写队列内完成。
public struct RepositorySync: Sendable {
    /// 仓库所在机器的命令执行器。
    public let runner: GitRunner

    /// 创建同步服务；认证由执行器提供。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// nil 表示全部远端，跳过设了 `skipFetchAll` 的远端；每个远端都使用 porcelain，并持续转发 stderr 进度。
    ///
    /// - Parameters:
    ///   - remote: 指定的远端；明确指定时即使设了 `skipFetchAll` 也照常获取。
    ///   - prune: 清理远端已删除的跟踪引用。
    ///   - allTags: 在默认 refspec 之外获取全部标签。
    ///   - submodules: 同时获取全部已检出子模块的新提交。
    ///   - onRemote: 每个远端开始获取前调用，参数是远端名；子模块的获取接在最后一个远端之后。
    public func fetch(
        remote: String? = nil,
        prune: Bool = false,
        allTags: Bool = false,
        submodules: Bool = false,
        onRemote: (@Sendable (String) -> Void)? = nil,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws -> [RemoteReferenceUpdate] {
        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)

            let selected = try await service.fetchTargets(remote)
            var updates: [RemoteReferenceUpdate] = []

            for name in selected {
                try Task.checkCancellation()
                onRemote?(name)

                var arguments = [
                    "fetch", "--porcelain", "--progress", "--no-recurse-submodules", "--no-auto-maintenance",
                    prune ? "--prune" : "--no-prune",
                ]

                if allTags {
                    arguments.append("--tags")
                }

                let result = try await runner.execute(arguments + ["--", name], onOutput: onOutput)
                updates += try RemoteReferenceUpdate.parseFetch(result.standardOutput)
            }

            if submodules, !selected.isEmpty {
                try await service.fetchSubmodules(onOutput: onOutput)
            }

            return updates
        }
    }

    /// 自动获取可以获取的远端：去掉设了 `skipFetchAll` 的；本机仓库再去掉地址解析不出主机的，规则见 ``RemoteAddress/host(in:)``。
    ///
    /// 地址取 `remote get-url` 的结果，即经 `url.<base>.insteadOf` 改写后的第一个地址；读不出地址时按解析不出主机处理。
    ///
    /// - Parameters:
    ///   - remotes: 到期的远端，结果保持它们的顺序。
    ///   - requiresHost: 本机仓库传 true；服务器仓库的地址由服务器上的 Git 解释，不在这里判断。
    public func autoFetchTargets(among remotes: [String], requiresHost: Bool) async throws -> [String] {
        let skipped = try await skippedRemotes()
        var targets: [String] = []

        for name in remotes where !skipped.contains(name) {
            try Task.checkCancellation()

            if requiresHost {
                let result = try? await runner.execute(["remote", "get-url", name])
                let url = result.map { String(decoding: $0.standardOutput, as: UTF8.self) } ?? ""

                guard RemoteAddress.host(in: url.trimmingCharacters(in: .newlines)) != nil else {
                    continue
                }
            }

            targets.append(name)
        }

        return targets
    }

    /// 获取选定分支后显式执行 merge 或 rebase，两个阶段共用同一写锁。
    ///
    /// 已跟踪的文件有改动或冲突时不开始；只有未跟踪的文件时照常执行，会覆盖同名未跟踪文件时由 Git 拒绝。
    public func pull(
        remote: String? = nil,
        branch: String? = nil,
        rebase: Bool,
        verifySignatures: Bool = false,
        skipHooks: Bool = false,
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws {
        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)

            let status = try await runner.status()

            guard let current = status.branch.head, status.branch.oid != nil else {
                throw RepositorySyncError.requiresBranch
            }

            guard !Self.hasTrackedChanges(status) else {
                throw RepositorySyncError.dirtyWorkingCopy(rebase: rebase)
            }

            let target = try await service.pullTarget(remote: remote, branch: branch, current: current)
            let fetched = try await service.fetchPullTarget(target, onOutput: onOutput)

            guard rebase else {
                var options = MergeOptions()
                options.verifySignatures = verifySignatures
                options.skipHooks = skipHooks

                // 合并 FETCH_HEAD 本身，说明写成 “Merge branch '<分支>' of <远端地址>”
                try await service.performMerge("FETCH_HEAD", options: options, onOutput: onOutput)
                return
            }

            // 变基没有 merge 的签名校验参数，先单独校验取回的提交
            if verifySignatures {
                _ = try await runner.execute(["verify-commit", fetched], onOutput: onOutput)
            }

            try await service.rebaseCurrentBranch(onto: fetched, skipHooks: skipHooks, onOutput: onOutput)
        }
    }

    /// 预览不改动工作树；merge-tree 生成的临时树对象仍由仓库队列串行调度。
    public func previewMerge(_ revision: String) async throws -> MergePreview {
        do {
            let references = RepositoryReferences(runner: runner)
            let head = try await references.resolve("HEAD")
            let target = try await references.resolve(revision)

            let ancestor = try await runner.execute(
                ["merge-base", "--is-ancestor", target, head],
                acceptedExitCodes: [0, 1]
            )

            if ancestor.exitCode == 0 {
                return .unchanged
            }

            let result = try await runner.execute(
                ["merge-tree", "--write-tree", "--name-only", "-z", "--no-messages", head, target],
                acceptedExitCodes: [0, 1]
            )

            let fields = result.standardOutput
                .split(separator: 0)
                .map { String(decoding: $0, as: UTF8.self) }

            guard let tree = fields.first, GitObjectID.isValid(tree) else {
                throw RepositoryReadError.malformedOutput("merge-tree")
            }

            return result.exitCode == 0 ? .clean : .conflicts(Array(fields.dropFirst()))
        } catch {
            if Task.isCancelled || ((error as? GitError)?.isCancelled ?? false) || error is CancellationError {
                throw CancellationError()
            }

            if error is RemoteConnectionError {
                throw error
            }

            let details =
                (error as? GitError)
                    .map { String(decoding: $0.result.standardError + $0.result.standardOutput, as: UTF8.self) }
                    ?? String(describing: error)

            return .unavailable(details)
        }
    }

    /// 合并，停在待解决的冲突上时不当作失败。
    ///
    /// - Returns: 停在待解决的冲突上时为 ``MergeOutcome/conflicts``；其它失败照原样抛出 Git 的错误。
    @discardableResult
    public func merge(
        _ revision: String,
        options: MergeOptions = MergeOptions(),
        onOutput: (@Sendable (GitOutputEvent) -> Void)? = nil
    ) async throws -> MergeOutcome {
        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)

            do {
                try await service.performMerge(revision, options: options, onOutput: onOutput)
                return .merged
            } catch let error as GitError where error.exitCode == 1 {
                // 钩子与签名校验失败同样以 1 退出；只有留下合并状态并有未合并的文件才是停在冲突上
                let marker = options.squash ? "SQUASH_MSG" : "MERGE_HEAD"

                guard try await WorkingCopyOperations(runner: runner).stoppedOnConflicts(marker: marker) else {
                    throw error
                }

                return .conflicts
            }
        }
    }

    /// 执行合并；冲突与其它失败一样抛出 Git 的错误，须在写事务中调用。
    ///
    /// 合并前再次读取工作区，避免对话框打开期间新增的改动被覆盖；未跟踪的文件不挡住合并，会被覆盖时由 Git 拒绝。
    func performMerge(
        _ revision: String,
        options: MergeOptions,
        onOutput: (@Sendable (GitOutputEvent) -> Void)?
    ) async throws {
        guard try await !Self.hasTrackedChanges(runner.status()) else {
            throw RepositorySyncError.dirtyWorkingCopy(rebase: false)
        }

        // 先核对是一个提交；合并时交给 Git 的是名字，提交说明用 Git 对这个名字的默认写法
        _ = try await RepositoryReferences(runner: runner).resolve(revision)
        let name = revision.hasPrefix("refs/") ? try await shortName(of: revision) : revision

        var arguments = ["-c", "merge.autoStash=false", "merge", "--no-edit", "--no-autostash"]

        // 压缩合并留下暂存区，普通合并明确指定快进与提交策略。
        if options.squash {
            arguments += ["--squash", "--ff", "--no-commit"]
        } else {
            arguments += [options.alwaysCreateCommit ? "--no-ff" : "--ff"]
            arguments += [options.commit ? "--commit" : "--no-commit"]
        }

        arguments.append(
            options.verifySignatures && !options.squash ? "--verify-signatures" : "--no-verify-signatures"
        )

        if options.skipHooks {
            arguments.append("--no-verify")
        }

        _ = try await runner.execute(arguments + ["--end-of-options", name], onOutput: onOutput)
    }

    /// 引用不含糊的短名，如 `feature`、`origin/main`；与标签同名时带上 `heads/` 这类前缀。
    ///
    /// Git 的默认合并说明照抄交给它的名字，完整引用名会写成 “Merge branch 'refs/heads/feature'”。
    private func shortName(of reference: String) async throws -> String {
        // 调用方只交来 refs/ 开头的名字，不会被当成选项
        let output = try await runner.run(["rev-parse", "--abbrev-ref", reference])
        let name = String(decoding: output, as: UTF8.self).trimmingCharacters(in: .newlines)

        return name.isEmpty ? reference : name
    }
}

// MARK: - Helpers

extension RepositorySync {
    /// 解析 `config -z --get-regexp` 读出的 `remote.<名称>.skipFetchAll`，返回自动获取与获取全部远端时跳过的远端。
    ///
    /// 键的第一个点与最后一个点之间是远端名，名字本身可以含点；只写键不写值同样表示真。
    static func skippedRemotes(in data: Data) throws -> Set<String> {
        var skipped = Set<String>()

        for record in data.split(separator: 0) {
            let key = String(decoding: record.prefix { $0 != 10 }, as: UTF8.self)
            let value = record.firstIndex(of: 10).map { String(decoding: record[($0 + 1)...], as: UTF8.self) }

            guard
                key.hasPrefix("remote."),
                let last = key.lastIndex(of: "."),
                last > key.index(key.startIndex, offsetBy: 6),
                key[key.index(after: last)...].lowercased() == "skipfetchall"
            else {
                throw RepositoryReadError.malformedOutput("remote config")
            }

            // 同一个键出现多次时，Git 采用最后一次的值
            let name = String(key[key.index(key.startIndex, offsetBy: 7) ..< last])

            if ["true", "yes", "on", "1", ""].contains(value?.lowercased() ?? "") {
                skipped.insert(name)
            } else {
                skipped.remove(name)
            }
        }

        return skipped
    }

    /// 已跟踪的文件有没有暂存、未暂存的改动或冲突；未跟踪与忽略的文件不算。
    private static func hasTrackedChanges(_ status: WorkingCopyStatus) -> Bool {
        status.entries.contains { $0.kind == .tracked || $0.kind == .conflicted }
    }

    /// 把当前分支变基到指定提交上；关掉自动储藏与编辑器，钩子按选择运行。
    func rebaseCurrentBranch(
        onto target: String,
        skipHooks: Bool,
        onOutput: (@Sendable (GitOutputEvent) -> Void)?
    ) async throws {
        _ = try await runner.execute(
            [
                "-c", "core.editor=:",
                "-c", "rebase.autoStash=false",
                "rebase", "--merge", "--no-autostash", "--no-rebase-merges", "--no-update-refs",
                skipHooks ? "--no-verify" : "--verify",
                target,
            ],
            onOutput: onOutput
        )
    }

    /// 未显式指定来源时读取当前分支的跟踪信息，缺失时保留 Git 的原始错误。
    func pullTarget(
        remote: String?,
        branch: String?,
        current: String
    ) async throws -> (remote: String, branch: String) {
        let references = RepositoryReferences(runner: runner)
        let snapshot = try await references.snapshot()
        let head = snapshot.references.first { $0.id == "refs/heads/" + current }

        guard
            let remote = remote ?? head?.upstreamRemote,
            let branch = branch ?? head?.upstreamBranch
        else {
            _ = try await runner.run(["rev-parse", "--verify", "@{upstream}"])
            throw RepositorySyncError.requiresBranch
        }

        guard remote == "." || snapshot.remotes.contains(where: { $0.name == remote }) else {
            throw RepositorySyncError.missingRemote
        }

        guard branch.hasPrefix("refs/heads/") else {
            throw RepositoryReadError.invalidQuery
        }

        try await references.validate(name: String(branch.dropFirst(11)))
        return (remote, branch)
    }

    /// 只获取拉取目标这一个分支，返回本次获取写入 FETCH_HEAD 的提交。
    func fetchPullTarget(
        _ target: (remote: String, branch: String),
        onOutput: (@Sendable (GitOutputEvent) -> Void)?
    ) async throws -> String {
        let result = try await runner.execute(
            [
                "fetch", "--porcelain", "--progress", "--no-recurse-submodules", "--no-auto-maintenance",
                "--no-tags", "--", target.remote, target.branch,
            ],
            onOutput: onOutput
        )

        _ = try RemoteReferenceUpdate.parseFetch(result.standardOutput)

        // FETCH_HEAD 固定为本次单分支获取结果，不能复用可能陈旧的跟踪引用。
        return try await RepositoryReferences(runner: runner).resolve("FETCH_HEAD")
    }

    /// 要获取的远端：指定的远端必须存在；未指定时是全部远端，去掉设了 `skipFetchAll` 的。
    private func fetchTargets(_ remote: String?) async throws -> [String] {
        let remotes = try await RepositoryReferences(runner: runner).snapshot().remotes.map(\.name)

        guard !remotes.isEmpty, remote.map(remotes.contains) ?? true else {
            throw RepositorySyncError.missingRemote
        }

        if let remote {
            return [remote]
        }

        let skipped = try await skippedRemotes()
        return remotes.filter { !skipped.contains($0) }
    }

    /// 设了 `skipFetchAll` 的远端。
    private func skippedRemotes() async throws -> Set<String> {
        // 没有任何记录时 config 以 1 退出，是正常的空结果
        let result = try await runner.execute(
            ["config", "-z", "--get-regexp", "^remote\\..*\\.skipfetchall$"],
            acceptedExitCodes: [0, 1]
        )

        return try Self.skippedRemotes(in: result.standardOutput)
    }

    /// porcelain 输出不能与递归子模块同用，子模块在仓库本身获取完之后逐个获取。
    private func fetchSubmodules(onOutput: (@Sendable (GitOutputEvent) -> Void)?) async throws {
        _ = try await runner.execute(
            [
                "submodule", "--quiet", "foreach", "--recursive",
                "git fetch --progress --no-auto-maintenance",
            ],
            onOutput: onOutput
        )
    }
}
