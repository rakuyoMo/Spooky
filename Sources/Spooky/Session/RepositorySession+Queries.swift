import Foundation
import SpookyMacAdapters

// MARK: - RepositorySession Queries

extension RepositorySession {
    /// 仓库当前是否已建立可用的命令通道。
    var isConnected: Bool {
        runner != nil
    }

    /// 列出本机可用的签名密钥。
    ///
    /// - Parameter configuredProgram: 显式配置的本机 `gpg.program`；未配置时为 nil。
    func localSigningKeys(configuredProgram: String? = nil) async -> [SigningKey] {
        await engine.hosts.localSigningKeys(configuredProgram: configuredProgram)
    }

    /// 读取当前仓库生效的 `gpg.openpgp.program` 或 `gpg.program` 路径；未配置或无法读取时返回 nil。
    func effectiveGPGProgram() async -> String? {
        guard let runner else {
            return nil
        }

        return try? await SigningKeys.effectiveGPGProgram(runner: runner)
    }

    /// 探测本机可用的 GPG 程序与版本。
    ///
    /// - Parameter configuredProgram: 显式配置的本机 `gpg.program`；未配置时为 nil。
    func resolveLocalGPG(configuredProgram: String? = nil) async -> LocalGPGAvailability {
        await engine.hosts.resolveLocalGPG(configuredProgram: configuredProgram)
    }

    /// 在本机 GPG 钥匙环中新建签名专用 GPG 密钥并返回其签名密钥记录。
    func createLocalGPGKey(
        _ request: CreateGPGKeyRequest,
        configuredProgram: String? = nil
    ) async throws -> SigningKey {
        try await engine.hosts.createLocalGPGKey(
            request,
            configuredProgram: configuredProgram
        )
    }

    /// 预检当前服务器仓库生效的 GPG 程序是否可用且满足最低版本要求（`2.1.0`）。
    func checkRemoteGPG() async throws -> GnuPGVersion {
        guard let runner else {
            throw GPGKeyCreationError.remoteUnavailable
        }

        return try await SigningKeys.checkRemoteGPG(runner: runner)
    }

    /// 将本机已生成的 GPG 私钥导出并经加密 SSH 通道导入当前服务器仓库及写入 `ultimate` 信任度。
    func importLocalGPGKeyToRemote(
        fingerprint: String,
        passphrase: String,
        configuredLocalProgram: String? = nil
    ) async throws {
        guard let runner else {
            throw GPGKeyCreationError.remoteUnavailable
        }

        try await SigningKeys.importLocalGPGKeyToRemote(
            runner: runner,
            fingerprint: fingerprint,
            passphrase: passphrase,
            configuredLocalProgram: configuredLocalProgram
        )
    }

    /// 仅对已导入当前服务器仓库的指定指纹核对签名私钥并幂等写入 `ultimate` 信任度。
    func trustRemoteGPGKey(fingerprint: String) async throws {
        guard let runner else {
            throw GPGKeyCreationError.remoteUnavailable
        }

        try await SigningKeys.trustRemoteGPGKey(
            runner: runner,
            fingerprint: fingerprint
        )
    }

    /// 为签名存储绑定当前仓库的提交与标签签名校验器。
    func bindSignatures(for runner: GitRunner) {
        signatures.bind(runner: runner)
    }

    /// 清空并解除签名存储对当前仓库的绑定。
    func clearSignatures() {
        signatures.reset()
        signatures.bind(runner: nil)
    }

    /// 校验分支名称是否符合 Git 引用规则。
    func validateBranchName(_ name: String) async throws {
        let runner = try requireRunner()
        try await RepositoryReferences(runner: runner).validate(name: name)
    }

    /// 校验标签名称是否符合 Git 引用规则。
    func validateTagName(_ name: String) async throws {
        let runner = try requireRunner()
        try await RepositoryReferences(runner: runner).validate(tag: name)
    }

    /// 校验远端名称是否符合 Git 规则。
    func validateRemoteName(_ name: String) async throws {
        let runner = try requireRunner()
        try await RepositoryReferences(runner: runner).validate(remote: name)
    }

    /// 校验远端 refspec 是否符合 Git 规则。
    func validateRefspec(_ value: String, push: Bool) async throws {
        let runner = try requireRunner()
        try await RepositoryReferences(runner: runner).validate(refspec: value, push: push)
    }

    /// 将版本表达式解析为完整提交哈希。
    func resolveRevision(_ input: String) async throws -> String {
        let runner = try requireRunner()
        return try await RepositoryReferences(runner: runner).resolve(input)
    }

    /// 读取全部分支的元数据（如父分支与固定状态）。
    func branchMetadata() async throws -> [String: BranchMetadata] {
        let runner = try requireRunner()
        return try await RepositoryReferences(runner: runner).metadata()
    }

    /// 比较指定分支相对基准提交的领先与冲突情况。
    func compareBranch(_ branch: RepositoryReference, toBase base: String) async throws -> BranchComparison? {
        let runner = try requireRunner()

        return try await RepositoryReferences(runner: runner)
            .compare([branch.id: branch.objectID], toBase: base)[branch.id]
    }

    /// 读取全部远端的配置项。
    func remoteConfigurations() async throws -> [RemoteConfiguration] {
        let runner = try requireRunner()
        return try await RepositoryRemotes(runner: runner).configurations()
    }

    /// 读取指定远端的配置项；不存在时返回 nil。
    func remoteConfiguration(named name: String) async throws -> RemoteConfiguration? {
        try await remoteConfigurations().first { $0.name == name }
    }

    /// 并发加载仓库设置页所需的本地配置、概况与 LFS 状态。
    func loadRepositorySettingsSnapshot() async throws -> (
        settings: RepositorySettings,
        summary: RepositorySummary,
        lfs: LFSStatus
    ) {
        let runner = try requireRunner()

        async let settings = runner.repositorySettings()
        async let summary = runner.repositorySummary()
        async let lfs = RepositoryLFS(runner: runner).status()

        return try await (settings, summary, lfs)
    }

    /// 预览强推本地分支到远端分支时的提交数与 lease 状态。
    func previewForcePush(branch: String, destination: String) async throws -> ForcePushPreview {
        let runner = try requireRunner()
        return try await RepositorySync(runner: runner).forcePushPreview(branch: branch, destination: destination)
    }

    /// 预览将指定版本合并进当前分支的可合并性与冲突数。
    func previewMerge(_ revision: String) async throws -> MergePreview {
        let runner = try requireRunner()
        return try await RepositorySync(runner: runner).previewMerge(revision)
    }

    /// 构建重写操作的执行计划。
    func rewritePlan(_ action: RewriteAction) async throws -> RewritePlan {
        let runner = try requireRunner()
        return try await RepositoryRewrite(runner: runner).plan(action)
    }

    /// 预览从旧基点变基时将受影响的提交范围。
    func rebasePreview(from base: String) async throws -> RewriteImpact {
        let runner = try requireRunner()
        return try await RepositoryRewrite(runner: runner).rebasePreview(from: base)
    }

    /// 批量读取指定提交的元信息。
    func rewriteCommits(_ ids: [String]) async throws -> [HistoryCommit] {
        let runner = try requireRunner()
        return try await RepositoryRewrite(runner: runner).commits(ids)
    }

    /// 解析检出输入框对应的目标类型与提交。
    func checkoutTarget(for revision: String) async throws -> CheckoutTarget {
        let runner = try requireRunner()
        return try await RepositoryRewrite(runner: runner).checkoutTarget(for: revision)
    }

    /// 预览重置到指定版本时将离开当前分支的提交。
    func commitsLeaving(to revision: String) async throws -> [HistoryCommit] {
        let runner = try requireRunner()
        return try await RepositoryRewrite(runner: runner).commitsLeaving(to: revision)
    }

    /// 读取子模块仓库中远端的地址；不可读时返回 nil。
    func submoduleRemoteURL(of submodule: Submodule) async -> String? {
        guard let runner else {
            return nil
        }

        return try? await RepositorySubmodules(runner: runner).remoteURL(of: submodule)
    }

    /// 读取子模块中指定提交的可读名称；不可读时返回 nil。
    func submoduleRevisionName(of submodule: Submodule, commit: String) async -> String? {
        guard let runner else {
            return nil
        }

        return try? await RepositorySubmodules(runner: runner).revisionName(of: submodule, commit: commit)
    }

    /// 列出指定版本树中的全部条目。
    func files(in revision: String) async throws -> [TreeEntry] {
        let runner = try requireRunner()
        return try await RepositoryFileViews(runner: runner).files(in: revision)
    }

    /// 列出指定树对象在某目录下的直接子条目。
    func treeEntries(ofTree tree: String, in directory: String) async throws -> [TreeEntry] {
        let runner = try requireRunner()
        return try await RepositoryFileViews(runner: runner).entries(ofTree: tree, in: directory)
    }

    /// 读取单个提交的变更文件列表。
    func commitChanges(in commitID: String) async throws -> [CommitFileChange] {
        let runner = try requireRunner()
        return try await RepositoryHistory(runner: runner).changes(in: commitID)
    }

    /// 为快速操作按哈希或提交说明搜索提交，并标明该提交是否可从 HEAD 到达。
    func searchQuickActionCommits(
        matching query: String,
        isHash: Bool
    ) async throws -> [(commit: HistoryCommit, onHead: Bool)] {
        guard let runner, let head = status?.branch.oid else {
            return []
        }

        let historyClient = RepositoryHistory(runner: runner)

        guard isHash else {
            let message = HistoryQuery(conditions: [HistorySearchCondition(kind: .message, text: query)])
            let page = try await historyClient.page(roots: [head], query: message, limit: 100)
            return page.commits.map { ($0, true) }
        }

        // 哈希在所有引用与 HEAD 可达的提交里解析，再判断它能否从 HEAD 到达
        let tips = history.snapshot?.references.filter { $0.objectType == "commit" }.map(\.objectID) ?? []
        let roots = Array(Set(tips + [head])).sorted()
        let lookup = HistoryQuery(conditions: [HistorySearchCondition(kind: .hash, text: query)])

        guard let commit = try await historyClient.page(roots: roots, query: lookup, limit: 1).commits.first else {
            return []
        }

        return [(commit, try await historyClient.contains(commit.id, roots: [head]))]
    }
}

// MARK: - Child State Triggers

extension RepositorySession {
    /// 加载当前仓库的 Reflog 列表。
    func loadReflog() {
        guard let runner, let repository else {
            return
        }

        reflog.load(runner: runner, location: repository)
    }

    /// 重新加载储藏列表。
    func refreshStashes() {
        guard let runner else {
            return
        }

        stashes.refresh(runner: runner)
    }

    /// 刷新分支审查状态与各分支关联的托管请求状态。
    func updateBranchesReview(_ state: BranchesReviewState) async {
        state.update(
            snapshot: history.snapshot,
            head: status?.branch.head,
            runner: runner
        )

        if let runner {
            await pullRequests.loadBranchRequests(runner: runner, upstreamRemote: headBranch?.upstreamRemote)
        }
    }

    /// 打开版本选择器并加载从 HEAD 起的提交。
    func openCommitSelector(_ state: CommitSelectorState) {
        state.open(runner: runner, head: status?.branch.oid)
    }

    /// 切换拉取请求视图的远端。
    func selectPullRequestRemote(_ name: String) {
        guard let runner, !name.isEmpty else {
            return
        }

        pullRequests.select(remote: name, runner: runner)
    }

    /// 切换拉取请求视图是否包含已关闭项。
    func selectPullRequests(includesClosed: Bool) {
        guard let runner else {
            return
        }

        pullRequests.select(includesClosed: includesClosed, runner: runner)
    }

    /// 选中指定拉取请求并加载其详情。
    func selectPullRequest(_ id: PullRequestID?) {
        guard let runner else {
            return
        }

        pullRequests.select(id, runner: runner)
    }

    /// 读取文件历史搜索补全所需的贡献者列表。
    func fileHistoryContributors() async -> RepositoryContributors? {
        guard let runner = fileHistory.runner, let head = fileHistory.head else {
            return nil
        }

        return await history.suggestions.contributors(runner: runner, head: head)
    }

    /// 构建服务器仓库的本机位置设置表单；非服务器仓库或尚未连接时返回 nil。
    func makeLocalLocationForm(reason: String? = nil, failure: String? = nil) -> LocalLocationForm? {
        guard let host = repository?.host, let runner else {
            return nil
        }

        return LocalLocationForm(
            mounts: mounts,
            host: host,
            runner: runner,
            reason: reason,
            failure: failure
        )
    }

    /// 以交互模式重新挂载当前服务器仓库。
    func mountRepositoryInteractively() async {
        guard let host = repository?.host, let runner else {
            return
        }

        await mounts.mountRepository(host: host, runner: runner, interactive: true)
    }
}

// MARK: - Private

extension RepositorySession {
    /// 取得当前命令通道；仓库未连接时抛出取消错误以中止只读查询。
    private func requireRunner() throws -> GitRunner {
        guard let runner else {
            throw CancellationError()
        }

        return runner
    }
}

// MARK: - CommitFileDiffSource Factory

extension CommitFileDiffSource {
    /// 由纯值补丁描述符与仓库命令通道构造只读补丁来源。
    init(runner: GitRunner, descriptor: CommitFileDiffDescriptor) {
        self.init(
            runner: runner,
            commit: descriptor.commit,
            file: descriptor.file,
            base: descriptor.base,
            mergeMode: descriptor.mergeMode
        )
    }

    /// 基于仓库命令通道构造只读补丁来源，将 Git 对象与补丁读取限制在引擎边界内。
    init(
        runner: GitRunner,
        commit: String,
        file: CommitFileChange,
        base: String? = nil,
        mergeMode: MergeDiffMode = .firstParent
    ) {
        self.init(
            commit: commit,
            file: file,
            base: base,
            mergeMode: mergeMode,
            fullDiffLoader: { options, threshold in
                if let base {
                    try? await RevisionComparison(runner: runner, base: base, target: commit)
                        .diff(of: file, options: options, warningKilobytes: threshold)
                } else {
                    try? await RepositoryHistory(runner: runner).diff(
                        in: commit,
                        file: file,
                        mergeMode: mergeMode,
                        options: options,
                        warningKilobytes: threshold
                    )
                }
            },
            blobSyntaxLoader: { oldObjectID, oldPath, newObjectID, newPath, warningBytes in
                guard
                    let spans = try await runner.highlightDiffBlobs(
                        oldObjectID: oldObjectID,
                        oldPath: oldPath,
                        newObjectID: newObjectID,
                        newPath: newPath,
                        warningBytes: warningBytes
                    )
                else {
                    return nil
                }

                return DiffSyntax(old: spans.old, new: spans.new)
            },
            newBlobLinesLoader: { newObjectID in
                guard let data = try? await runner.readBlob(objectID: newObjectID) else {
                    return nil
                }

                return DiffEntireFile.splitBlobLines(data)
            },
            imageLoader: { diffFile in
                try await DiffImageSource(runner: runner).contents(
                    of: diffFile,
                    path: file.path,
                    newFromWorkingTree: false
                )
            }
        )
    }
}

// MARK: - State Diff Source Bridges

extension RepositorySession {
    /// 按纯值补丁描述符构造只读补丁来源。
    func diffSource(for descriptor: CommitFileDiffDescriptor) -> CommitFileDiffSource? {
        runner.map { CommitFileDiffSource(runner: $0, descriptor: descriptor) }
    }
}

extension FileHistoryState {
    /// 由纯值补丁描述符构造只读补丁来源，供视图层的只读 Diff 视图消费。
    var detailSource: CommitFileDiffSource? {
        guard let runner, let descriptor = detailDescriptor else {
            return nil
        }

        return CommitFileDiffSource(runner: runner, descriptor: descriptor)
    }
}

extension RepositoryHistoryState {
    /// 由纯值补丁描述符构造只读补丁来源，供提交详情视图消费。
    func diffSource(path: String) -> CommitFileDiffSource? {
        guard let runner, let descriptor = diffDescriptor(path: path) else {
            return nil
        }

        return CommitFileDiffSource(runner: runner, descriptor: descriptor)
    }
}

extension RevisionComparisonState {
    /// 由纯值补丁描述符构造只读补丁来源，供版本比较视图消费。
    func diffSource(path: String) -> CommitFileDiffSource? {
        guard let runner, let descriptor = diffDescriptor(path: path) else {
            return nil
        }

        return CommitFileDiffSource(runner: runner, descriptor: descriptor)
    }
}

extension RepositoryStashState {
    /// 由纯值补丁描述符构造只读补丁来源，供储藏详情视图消费。
    func diffSource(path: String) -> CommitFileDiffSource? {
        guard let runner, let descriptor = diffDescriptor(path: path) else {
            return nil
        }

        return CommitFileDiffSource(runner: runner, descriptor: descriptor)
    }
}
