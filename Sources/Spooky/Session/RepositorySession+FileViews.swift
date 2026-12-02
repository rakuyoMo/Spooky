import Foundation
import SpookyDomain
import SpookyMacAdapters

// MARK: - FileViewError

/// 文件视图动作的前置条件不满足，界面负责本地化。
enum FileViewError: Error {
    /// 所选版本中没有这个文件，无法导出。
    case missingAtRevision
}

// MARK: - File Views

extension RepositorySession {
    /// 打开文件历史，从当前 HEAD 开始列出修改过这个文件的提交。
    func showFileHistory(_ path: String) {
        guard let runner else {
            return
        }

        fileHistory.open(path.hasSuffix("/") ? String(path.dropLast()) : path, head: status?.branch.oid, runner: runner)
        activeView = .fileHistory

        // 从文件历史里换文件时搜索框保留内容，新文件沿用同样的筛选
        fileHistory.search(searchText)
        onActiveViewChange?()
    }

    /// 打开某个版本的文件原文或逐行追溯。
    ///
    /// - Parameter revision: 提交的完整哈希；nil 表示跟随当前 HEAD。
    func showFile(_ path: String, at revision: String?, mode: FileContentMode) {
        guard let runner else {
            return
        }

        fileContent.open(path, revision: revision, mode: mode, head: status?.branch.oid, runner: runner)
        activeView = .fileContent
        onActiveViewChange?()
    }

    /// 回到历史，打开这个提交的整页详情；提交不在已加载的分页里也能显示。
    ///
    /// 先核对它在历史里的位置，排得很靠后时询问；取消时视图与历史都不变。
    func showCommit(_ commit: HistoryCommit) {
        history.confirmLookup(commit.id) { [weak self] in
            guard let self else {
                return
            }

            activeView = .history
            history.reveal(commit)
            onActiveViewChange?()
        }
    }

    /// 按哈希回到提交：先读取它的元信息，再打开整页详情。
    func showCommit(id: String) {
        guard let runner, let repository else {
            return
        }

        let request = generation

        Task { [weak self] in
            do {
                // 以这个提交为根的第一条记录就是它自己
                let page = try await RepositoryHistory(runner: runner).page(roots: [id], limit: 1)

                guard let self, generation == request, let commit = page.commits.first else {
                    return
                }

                showCommit(commit)
            } catch {
                guard let self, generation == request else {
                    return
                }

                onFailure?(CoreFailure(error: error, opening: false, location: repository))
            }
        }
    }

    /// 把文件的暂存区与工作区恢复到指定版本；确认里写明影响范围，服务器仓库写明在服务器上覆盖，并可以勾选不再提醒。
    func restoreFile(_ path: String, at revision: String) {
        guard canWrite else {
            return
        }

        confirmRestore([path], at: revision)
    }

    /// 确认后把文件恢复到指定版本：本机仓库每次确认，服务器仓库的这项确认可以关掉。
    ///
    /// - Parameters:
    ///   - paths: 仓库内的相对路径。
    ///   - revision: 恢复到的版本。
    func confirmRestore(_ paths: [String], at revision: String) {
        guard let repository else {
            return
        }

        let request = generation
        let prompt = ConfirmationPrompt.restoreFiles(
            paths: paths,
            shortRevision: String(revision.prefix(8)),
            location: repository
        )

        let perform = { [weak self] in
            guard let self, generation == request else { return }

            performGit(
                { runner, _ in
                    try await WorkingCopyOperations(runner: runner).restore(paths, to: revision)
                },
                operation: .files(.restoreFile),
                recordsActivity: false,
                undo: .reversible
            )
        }

        guard repository.host != nil else {
            onConfirm?(ConfirmationRequest(
                prompt: prompt,
                helpArticle: .restore,
                action: perform
            ))
            return
        }

        confirmOnServer(
            .restoreFiles,
            prompt: prompt,
            helpArticle: .restore,
            action: perform
        )
    }

    /// 把某个版本的文件导出到本机：保存路径经宿主桌面端口选择，内容取自仓库所在机器上的 Git 输出。
    func exportFile(_ path: String, at revision: String) {
        let request = generation

        Task<Void, Never> { [weak self] in
            guard
                let self,
                let destination = await engine.hostInteraction.chooseDestination(
                    for: .exportSingleFile(suggestedName: Self.fileName(path))
                ),
                generation == request
            else { return }

            withContents(of: path, at: revision) { data in
                try data.write(to: destination)
            }
        }
    }

    /// 拼装待复制的路径文本，每行一个；完整路径带仓库位置与服务器主机前缀。
    func formattedPaths(_ paths: [String], relative: Bool) -> String? {
        guard let repository else {
            return nil
        }

        let lines = relative ? paths : paths.map { repository.displayPath + "/" + $0 }
        return lines.joined(separator: "\n")
    }

    /// 把仓库内的路径放进系统剪贴板，每行一个。
    ///
    /// - Parameters:
    ///   - paths: 仓库内的相对路径。
    ///   - relative: 只写相对路径。
    func copyPaths(_ paths: [String], relative: Bool) {
        guard let text = formattedPaths(paths, relative: relative) else {
            return
        }

        engine.hostInteraction.copyText(text)
    }

    /// 原文与 Blame 读 HEAD 里的文件：HEAD 里没有它时（新增、未跟踪、被忽略、重命名或复制后的新路径，
    /// 冲突里我方新增或删除）不可用；是否二进制另在打开菜单时读取。
    func canShowFile(_ entries: [StatusEntry]) -> Bool {
        guard status?.branch.oid != nil, !entries.isEmpty else { return false }

        return entries.allSatisfy { entry in
            switch entry.kind {
            case .untracked, .ignored: false
            case .conflicted: ![.added, .deleted].contains(entry.staged)
            case .tracked, .unchanged: ![.added, .renamed, .copied].contains(entry.staged)
            }
        }
    }

    /// 这些路径里 Git 当作二进制的文件；只在打开菜单时读一次，不进常规轮询。
    ///
    /// 读取失败或期间换了仓库时为 nil。
    func binaryPaths(_ paths: [String]) async -> Set<String>? {
        guard let runner, !paths.isEmpty else { return nil }

        let request = generation
        let binary = try? await WorkingCopyOperations(runner: runner).binaryPaths(paths)

        return generation == request ? binary : nil
    }
}

// MARK: - Private

extension RepositorySession {
    /// 菜单与文件名使用路径的最后一段。
    static func fileName(_ path: String) -> String {
        path.split(separator: "/").last.map(String.init) ?? path
    }

    /// 读取某个版本的文件内容后交给动作；读取或动作失败时在窗口显示错误。
    private func withContents(
        of path: String,
        at revision: String,
        perform action: @escaping @MainActor (Data) throws -> Void
    ) {
        guard let runner, let repository else {
            return
        }

        let request = generation

        Task { [weak self] in
            do {
                let views = RepositoryFileViews(runner: runner)

                // 版本中没有这个文件或是子模块时没有可用的内容
                guard
                    let entry = try await views.storedEntry(for: path, in: revision),
                    entry.type == "blob"
                else { throw FileViewError.missingAtRevision }

                let data = try await views.contents(of: entry)

                guard let self, generation == request else {
                    return
                }

                try action(data)
            } catch {
                guard let self, generation == request else {
                    return
                }

                onFailure?(CoreFailure(error: error, opening: false, location: repository))
            }
        }
    }
}
