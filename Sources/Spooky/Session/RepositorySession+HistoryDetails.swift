import Foundation
import SpookyDomain
import SpookyMacAdapters

// MARK: - History Details

extension RepositorySession {
    /// 保存补丁时不带 `a/`、`b/` 前缀的持久化键，对话框与快速保存共用。
    static let omitsPatchPrefixesKey = EngineSettingsKey.omitsPatchPrefixes

    /// 历史里选中的两个提交，按列表顺序从新到旧；不是恰好两个时为空。
    var comparedCommits: (newer: HistoryCommit, older: HistoryCommit)? {
        let selected = history.commits.filter { history.selectedIDs.contains($0.id) }

        guard selected.count == 2 else {
            return nil
        }

        return (selected[0], selected[1])
    }

    /// 把文件树或变更集里的多个条目恢复到指定版本；只有一个条目时沿用单个文件的确认文案。
    func restoreItems(_ paths: [String], at revision: String) {
        guard canWrite, !paths.isEmpty else {
            return
        }

        confirmRestore(paths, at: revision)
    }

    /// 保存补丁：按住 ⌥ 的快速保存不弹选项对话框、不询问保存位置，沿用记住的去前缀选项，直接存进仓库根目录。
    ///
    /// 快速保存的补丁由仓库所在机器上的 Git 写出，服务器仓库的补丁留在服务器上；本机仓库保存后在 Finder 里选中这些补丁。
    func requestSavePatch(_ commits: [HistoryCommit], quick: Bool) {
        guard !commits.isEmpty else {
            return
        }

        guard quick else {
            onRevisionRequest?(.savePatch(commits))
            return
        }

        let omitsPrefixes = EngineSettings.load(from: engine.persistence).omitsPatchPrefixes
        let interaction = engine.hostInteraction

        // 列表从新到旧排列，补丁编号从最早的提交开始
        let ids = Array(commits.map(\.id).reversed())

        runPatchSave { runner, formatting in
            let paths = try await RevisionExport(runner: runner).savePatchesToRepositoryRoot(
                ids,
                omitsPrefixes: omitsPrefixes,
                formatting: formatting
            )

            // 服务器仓库的补丁写在服务器上，本机没有这些文件可以选中
            guard runner.location.localURL != nil else {
                return
            }

            await Self.revealPatches(paths.map { URL(filePath: $0) }, using: interaction)
        }
    }

    /// 选择本机目录后，把每个提交存成一个补丁文件；编号按提交从旧到新排列，保存后在 Finder 里选中这些补丁。
    func savePatches(_ commits: [HistoryCommit], omitsPrefixes: Bool) {
        let request = generation
        let interaction = engine.hostInteraction

        // 列表从新到旧排列，补丁编号从最早的提交开始
        let ids = Array(commits.map(\.id).reversed())

        Task<Void, Never> { [weak self] in
            guard
                let self,
                let directory = await interaction.chooseDestination(for: .savePatchDirectory),
                generation == request
            else { return }

            runPatchSave { runner, formatting in
                let files = try await RevisionExport(runner: runner).savePatches(
                    ids,
                    omitsPrefixes: omitsPrefixes,
                    to: directory,
                    formatting: formatting
                )

                await Self.revealPatches(files, using: interaction)
            }
        }
    }

    /// 选择本机位置后导出一个版本：归档存成 zip 文件；整棵树存成与仓库结构相同的新目录；所选条目导出进选定的目录。
    ///
    /// - Parameters:
    ///   - revision: 提交的完整哈希。
    ///   - paths: 只导出这些路径；为空时导出整棵树。
    func export(_ revision: String, paths: [String], archive: Bool) {
        guard let repository else {
            return
        }

        guard archive || paths.isEmpty else {
            chooseExportFolder(revision, paths: paths)
            return
        }

        let request = generation
        let name = paths.count == 1 ? Self.fileName(paths[0]) : repository.name + "-" + revision.prefix(8)

        Task<Void, Never> { [weak self] in
            guard
                let self,
                let destination = await engine.hostInteraction.chooseDestination(
                    for: .exportRevision(suggestedName: name, archive: archive)
                ),
                generation == request
            else { return }

            let descriptor: OperationDescriptor = archive ? .files(.createArchive) : .files(.exportFiles)

            runExport(descriptor) { runner in
                let export = RevisionExport(runner: runner)

                if archive {
                    try await export.archive(revision, paths: paths, format: .zip, to: destination)
                } else {
                    try await export.export(revision, to: destination)
                }
            }
        }
    }

    /// 把版本里的条目导出进目标目录；目录里已有同名文件或目录时先询问是否覆盖，取消时不动已有的内容。
    ///
    /// 条目放在它在仓库里的相对位置上，有的条目没写进去时其余照常导出，没写进去的条目与原因显示在错误详情里。
    ///
    /// - Parameters:
    ///   - revision: 提交的完整哈希。
    ///   - paths: 要导出的条目。
    ///   - folder: 本机上的目标目录。
    func confirmExport(_ revision: String, paths: [String], into folder: URL) {
        let perform: () -> Void = { [weak self] in
            self?.runExport(.files(.exportFiles)) { runner in
                try await RevisionExport(runner: runner).export(revision, paths: paths, into: folder)
            }
        }

        let existing = RevisionExport.existingItems(paths, in: folder)

        guard let first = existing.first else {
            perform()
            return
        }

        onConfirm?(ConfirmationRequest(
            prompt: .overwriteExportedFiles(
                first: first,
                count: existing.count,
                folderName: folder.lastPathComponent
            ),
            action: perform
        ))
    }

    /// 在历史详情里比较两个已解析的提交；从其它视图发起时先回到历史。
    func compare(base: RevisionComparisonState.Side, target: RevisionComparisonState.Side) {
        guard let runner else {
            return
        }

        if activeView != .history || history.showsCommitPage {
            activeView = .history
            history.showsCommitPage = false
            onActiveViewChange?()
        }

        comparison.open(base: base, target: target, runner: runner)
    }

    /// 比较选中的两个提交：默认从较早的到较新的，反向时从较新的到较早的。
    func compareSelectedCommits(reversed: Bool) {
        guard let (newer, older) = comparedCommits else {
            return
        }

        let (base, target) = reversed ? (newer, older) : (older, newer)

        compare(
            base: RevisionComparisonState.Side(id: base.id, title: base.shortID),
            target: RevisionComparisonState.Side(id: target.id, title: target.shortID)
        )
    }
}

// MARK: - Private

extension RepositorySession {
    /// 保存补丁成功后通过宿主桌面端口在文件管理器中选中写出的全部文件；一个文件都没写或已取消时不打开。
    private static func revealPatches(_ files: [URL], using interaction: any HostInteractionPort) {
        guard !files.isEmpty, !Task.isCancelled else {
            return
        }

        interaction.revealInFileManager(files)
    }

    /// 任务已取消，或者错误本身是取消；取消不算失败。
    private static func isCancellation(_ error: (any Error)?) -> Bool {
        Task.isCancelled
            || error is CancellationError
            || ((error as? GitError)?.isCancelled ?? false)
    }

    /// 导出所选条目时在本机选一个已有的目录，条目导出进这个目录。
    private func chooseExportFolder(_ revision: String, paths: [String]) {
        let request = generation

        Task { [weak self] in
            guard
                let self,
                let folder = await engine.hostInteraction.chooseDestination(for: .exportEntriesDirectory),
                generation == request
            else { return }

            confirmExport(revision, paths: paths, into: folder)
        }
    }

    /// 导出不改动 Git 的引用与暂存区，不进仓库的写队列；整次导出记一条进 Activity 的 Repository 页并提供取消，失败显示错误详情。
    private func runExport(
        _ descriptor: OperationDescriptor,
        operation: @escaping @Sendable (GitRunner) async throws -> Void
    ) {
        guard let runner, let repository else {
            return
        }

        let activity = RepositoryActivity(kind: .repository, repository: repository, operation: descriptor)
        let activities = activities
        activities.insert(activity)

        let task = Task { [weak self] in
            do {
                try await operation(runner)
                activity.status = Task.isCancelled ? .cancelled : .finished
            } catch {
                let cancelled = Self.isCancellation(error)
                activity.status = cancelled ? .cancelled : .failed

                if !cancelled {
                    self?.onFailure?(CoreFailure(error: error, opening: false, location: repository))
                }
            }

            activities.finish(activity)
        }

        activity.cancel = { task.cancel() }
    }

    /// 保存补丁不改动 Git 的引用与暂存区，不进仓库的写队列；每个提交那一次 `format-patch` 在 Activity 的 Repository 页记一条，
    /// 记录的取消按钮取消整次保存，后面的提交不再执行。失败显示错误详情，取消不提示。
    ///
    /// - Parameter operation: 保存本身；收到的闭包原样交给 `RevisionExport`，由它包住每个提交那一次执行。
    private func runPatchSave(
        _ operation: @escaping @Sendable (GitRunner, RevisionExport.PatchFormatting) async throws -> Void
    ) {
        guard let runner, let repository else {
            return
        }

        let activities = activities
        var task: Task<Void, Never>? = nil

        // 一个提交开始执行时插入进行中的记录
        let start: @MainActor () -> RepositoryActivity = {
            let activity = RepositoryActivity(
                kind: .repository,
                repository: repository,
                operation: .files(.formatPatch)
            )

            activity.cancel = { task?.cancel() }
            activities.insert(activity)
            return activity
        }

        // 这个提交执行完时写状态并结束记录：成功写 finished，取消写 cancelled，失败写 failed
        let end: @MainActor (RepositoryActivity, (any Error)?) -> Void = { activity, error in
            if Self.isCancellation(error) {
                activity.status = .cancelled
            } else {
                activity.status = error == nil ? .finished : .failed
            }

            activities.finish(activity)
        }

        task = Task { [weak self] in
            do {
                // 每个提交执行前插入记录，执行完按结果结束它；执行抛出的错误照常抛出，后面的提交不再执行
                try await operation(runner) { _, format in
                    let activity = await start()

                    do {
                        try await format()
                        await end(activity, nil)
                    } catch {
                        await end(activity, error)
                        throw error
                    }
                }
            } catch {
                // 取消不提示，失败显示错误详情
                guard !Self.isCancellation(error) else {
                    return
                }

                self?.onFailure?(CoreFailure(error: error, opening: false, location: repository))
            }
        }
    }
}
