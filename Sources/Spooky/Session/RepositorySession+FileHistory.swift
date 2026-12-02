import SpookyMacAdapters

// MARK: - File History Actions

extension RepositorySession {
    /// 未解析的目标与目录都不能读取为原文、Blame 或导出文件。
    func canReadFileHistory(_ target: FileHistoryTarget?) -> Bool {
        target?.allowsContent ?? false
    }

    /// 准备真实比较文件；根提交的空侧和第一父提交由共用工具入口处理。
    func compareFileHistory(_ commit: HistoryCommit) {
        guard let path = fileHistory.path, let runner else { return }
        let request = generation
        fileHistory.comparisonTask?.cancel()

        fileHistory.comparisonTask = Task { [weak self] in
            do {
                guard let self else { return }
                let files = try await fileHistoryComparisonFiles(commit, path: path)

                guard
                    generation == request, fileHistory.path == path,
                    !Task.isCancelled, !files.isEmpty
                else { return }

                openDiffTool(for: commit, files: files)
            } catch {
                guard let self, generation == request, fileHistory.path == path, !Task.isCancelled else { return }
                fileHistory.failure = CoreFailure(error: error, opening: false, location: runner.location)
            }
        }
    }

    /// 由菜单目标准备比较文件，返回完整新旧路径而不是当前详情的选中结果。
    func fileHistoryComparisonFiles(_ commit: HistoryCommit, path: String) async throws -> [ComparedFile] {
        guard let runner else { throw RepositoryReadError.invalidQuery }

        return try await activities.recordRead(
            [.read(.commitDiffs)],
            in: runner.location
        ) {
            let target = try await FileHistoryTarget.load(path: path, commit: commit, runner: runner)

            if target.needsDirectoryDiff {
                let changes = try await FileHistoryTarget.changes(path: path, commit: commit, runner: runner)
                return Self.comparedFiles(changes)
            }

            return [ComparedFile(path: path)]
        }
    }

    /// 入口执行时再次检查目标能力，不能绕过菜单禁用把目录交给内容读取。
    func showHistoryFile(_ path: String, commit: HistoryCommit, mode: FileContentMode) {
        guard fileHistory.path == path, canReadFileHistory(fileHistory.targets[commit.id]) else { return }
        showFile(path, at: commit.id, mode: mode)
    }
}
