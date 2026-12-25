import Foundation
import SpookyMacAdapters

// MARK: - DiffSelectionAppearance

/// 当前真正用于工作区 Diff 的主题与有效语法着色开关。
struct DiffSelectionAppearance: Equatable {
    /// 已按当前外观选出的主题。
    let theme: TextTheme

    /// 选择颜色使用语法着色的样式。
    let colorsSyntax: Bool
}

// MARK: - Diff

extension RepositorySession {
    /// 当前引擎的大 Diff 警告阈值换算成字节。
    var diffWarningBytes: Int {
        Self.diffWarningBytes(in: engine.persistence)
    }

    /// 从指定持久化端口读取大 Diff 警告阈值并换算成字节。
    static func diffWarningBytes(in persistence: any PersistencePort) -> Int {
        let kilobytes = EngineSettings.load(from: persistence).diffWarningKilobytes
        return max(0, min(kilobytes, Int.max / 1000)) * 1000
    }

    /// 轮询时的所选文件内容哈希；没有可比较的文件或读取失败时为 nil。
    static func contentHash(of entry: StatusEntry?, service: WorkingCopyOperations) async -> String? {
        guard let entry else {
            return nil
        }

        return try? await service.worktreeHash(of: entry)
    }

    /// 所选文件与已显示 Diff 的记录一致、但内容哈希不同，说明需要重读 Diff。
    func contentChanged(_ entry: StatusEntry?, hash: String?) -> Bool {
        guard
            let entry, let contentHash,
            contentHash.id == StatusRowID(path: entry.path, kind: entry.kind)
        else { return false }

        return contentHash.hash != hash
    }

    /// 暂存侧变化后重读 Diff；读取时按改动换到的那一侧、选中别的文件时换到的那一侧已经在读，不再读第二次。
    func diffSideChanged() {
        guard loadedDiffSide != diffSide else {
            return
        }

        loadDiff()
    }

    /// 只有当前生效主题改变且着色开启时清空选择，首次观察只记录基线。
    func diffAppearanceChanged(_ appearance: DiffSelectionAppearance) {
        diffSelectionAppearance = appearance

        let themeKey = Self.appearanceThemeKey(for: appearance.theme)

        if
            engineHandle.updateDiffAppearance(
                themeID: themeKey,
                colorsSyntax: appearance.colorsSyntax
            )
        {
            diffSelections.reconcile(diffSnapshot?.diff)
        }
    }

    /// 阈值改变清空选择并重读，当前文件的大 Diff 放行状态保持。
    func diffWarningThresholdChanged() {
        engineHandle.notifyDiffWarningThresholdChanged()
        loadDiff()
    }

    /// 开着 Diff 着色时为显示的 Diff 着色；没有全文时另取整文件上下文的 Diff，服务器仓库在服务器上生成。
    ///
    /// 全文补丁同样受大 Diff 警告阈值约束，超过阈值或识别不了语言时返回空，按纯文本显示。
    ///
    /// - Parameter entireFile: 另取的整文件补丁交给它，两栏展开折叠段时不再读取。
    func diffSyntax(
        for snapshot: DiffSnapshot,
        diff: RepositoryDiff,
        entireFile: DiffEntireFile? = nil
    ) async -> DiffSyntax? {
        let entry = snapshot.entry
        let oldPath = entry.originalPath ?? entry.path

        guard
            TextPreferences.colorsDiffSyntax,
            let runner,
            DiffSyntax.mayColor(diff, oldPath: oldPath, newPath: entry.path)
        else { return nil }

        var full = diff

        if !DiffSyntax.isEntireFile(diff, options: snapshot.options) {
            let patch = try? await WorkingCopyOperations(runner: runner)
                .patch(for: entry, side: snapshot.side, options: DiffOptions(showsEntireFile: true))

            guard
                let patch,
                patch.count <= diffWarningBytes,
                let parsed = try? RepositoryDiff(patch: patch)
            else { return nil }

            full = parsed
            entireFile?.store(parsed)
        }

        // 在当前任务中着色：视图换掉内容、任务取消时，尚未开始的着色直接跳过
        return await DiffSyntax.make(
            from: full,
            oldPath: oldPath,
            newPath: entry.path,
            fingerprint: snapshot.fingerprint
        )
    }

    /// 显示整个文件的 Diff，两栏展开折叠段时从中取未改动的行；服务器仓库在服务器上生成。
    ///
    /// 只取其中的几行显示，不受大 Diff 警告阈值约束；读取或解析失败时为 nil。
    func entireFileDiff(for snapshot: DiffSnapshot) async -> RepositoryDiff? {
        guard let runner else { return nil }

        let patch = try? await WorkingCopyOperations(runner: runner)
            .patch(for: snapshot.entry, side: snapshot.side, options: DiffOptions(showsEntireFile: true))

        return patch.flatMap { try? RepositoryDiff(patch: $0) }
    }

    /// 图片 Diff 两侧的内容：工作区相对暂存区时新的一侧读工作区所在机器上的文件，其余取对象库或 LFS 对象。
    func imageContents(of snapshot: DiffSnapshot, file: DiffFile) async throws -> DiffImageContents {
        guard let runner else {
            throw CancellationError()
        }

        return try await DiffImageSource(runner: runner).contents(
            of: file,
            path: snapshot.entry.path,
            newFromWorkingTree: snapshot.side == .unstaged
        )
    }
}

// MARK: - Diff

extension RepositorySession {
    /// 选区或暂存侧变化后取消旧 Diff，较晚完成的旧请求不会覆盖新选择。
    ///
    /// - Parameter records: 是否记进 Activity；自动刷新引起的重读不记。
    func loadDiff(records: Bool = true) {
        diffTask?.cancel()
        diffFailure = nil
        guard loadsRepositoryDetails, let repository, let runner, let entry = selectedEntry, entry.hasWorkingCopyDiff else {
            diffSnapshot = nil
            isLoadingDiff = false
            loadedDiffSide = nil
            diffSelections.reconcile(nil)
            return
        }

        if diffSide == .staged, !entry.hasStagedChanges { diffSide = .unstaged }
        if diffSide == .unstaged, !entry.hasUnstagedChanges { diffSide = .staged }
        let side = diffSide
        diffSelections.setScope(selectedID, side: side)
        loadedDiffSide = side
        let request = generation
        let showLarge = showsLargeDiff

        // 上下文与忽略空白取引擎运行配置，显示整个文件取本窗口的底栏开关
        let settings = EngineSettings.load(from: engine.persistence)
        var options = settings.diffOptions
        options.showsEntireFile = diffShowsEntireFile
        let diffOptions = options

        let threshold = settings.diffWarningKilobytes
        let service = WorkingCopyOperations(runner: runner)
        let remote = repository.host != nil
        let activities = activities

        // 只读显示的那一侧，记一条结构化只读操作
        let readOperation: OperationDescriptor = side == .staged ? .read(.stagedDiff) : .read(.unstagedDiff)

        isLoadingDiff = true
        diffTask = Task { [weak self] in
            do {
                let (hash, snapshot) = try await activities.recordRead(
                    [readOperation],
                    in: repository,
                    records: records
                ) {
                    // 服务器先记下内容哈希再读补丁：之后的修改一定使哈希不同，轮询不会漏掉。
                    let hash = remote ? try await service.worktreeHash(of: entry) : nil
                    let snapshot = try await service.diff(
                        for: entry,
                        side: side,
                        options: diffOptions,
                        warningKilobytes: threshold,
                        showLarge: showLarge
                    )

                    return (hash, snapshot)
                }

                guard let self, generation == request, !Task.isCancelled else { return }
                diffSelections.reconcile(snapshot.diff)
                diffSnapshot = snapshot
                contentHash = (StatusRowID(path: entry.path, kind: entry.kind), hash)
            } catch {
                guard let self, generation == request, !Task.isCancelled else { return }
                diffSnapshot = nil
                diffFailure = CoreFailure(error: error, opening: false, location: repository)
            }

            guard let self, generation == request, !Task.isCancelled else { return }
            isLoadingDiff = false
        }
    }
}

// MARK: - Private

extension RepositorySession {
    /// 生成包含完整外观字段的稳定比较键，确保仅修改字号或配色而不改 `id` 时也能触发选区重置。
    private static func appearanceThemeKey(for theme: TextTheme) -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]

        if
            let data = try? encoder.encode(theme),
            let encoded = String(data: data, encoding: .utf8)
        {
            return encoded
        }

        return "\(theme.id)|\(theme.name)|\(theme.fontName)|\(theme.fontSize)"
    }
}
