import AppKit
import SpookyKit

// MARK: - Availability

extension RepositorySession {
    /// 工作树的位置：与所属仓库在同一台机器上；失效的工作树不能打开，为 nil。仓库管理里的工作树行同样按它打开。
    ///
    /// - Parameters:
    ///   - worktree: 工作树。
    ///   - repository: 工作树所属的仓库。
    nonisolated static func location(of worktree: Worktree, in repository: RepositoryLocation) -> RepositoryLocation? {
        guard worktree.isValid else {
            return nil
        }

        switch repository {
        case .local: return .local(path: worktree.path)
        case .remote(let host, _): return .remote(host: host, path: worktree.path)
        }
    }

    /// 能否删除这个工作树：主工作树不能。
    func canRemove(_ worktree: Worktree) -> Bool {
        canWrite && !worktree.isMain && !worktree.isBare
    }

    /// 能否移动这个工作树：在能删除之外还要有效，Git 不移动目录已不在的工作树。
    func canMove(_ worktree: Worktree) -> Bool {
        canRemove(worktree) && worktree.isValid
    }

    /// 能否修复这个工作树：只有失效的工作树需要修复。
    func canRepair(_ worktree: Worktree) -> Bool {
        canWrite && !worktree.isValid && !worktree.isBare
    }

    /// 工作树在本窗口仓库所在机器上的位置；失效的工作树或没有打开仓库时为 nil。
    func location(of worktree: Worktree) -> RepositoryLocation? {
        repository.flatMap { Self.location(of: worktree, in: $0) }
    }
}

// MARK: - Navigation

extension RepositorySession {
    /// 在主视图显示一个工作树的详情。
    func showWorktree(_ path: String) {
        worktrees.selectedPath = path
        history.showsCommitPage = false
        activeView = .worktree
        onActiveViewChange?()
    }

    /// 打开工作树；失效的工作树响铃。
    func open(_ worktree: Worktree, in target: RepositoryOpenTarget) {
        guard let location = location(of: worktree), let onOpenRepository else {
            NSSound.beep()
            return
        }

        onOpenRepository(location, target)
    }

    /// 交给窗口呈现工作树的对话框。
    func requestWorktree(_ request: WorktreeRequest) {
        worktrees.onRequest?(request)
    }
}

// MARK: - Actions

extension RepositorySession {
    /// 新建工作树；建完窗口不变。
    ///
    /// - Parameters:
    ///   - path: 新工作树的绝对路径。
    ///   - revision: 检出的分支或版本。
    ///   - detach: 以分离 HEAD 检出。
    ///   - force: 分支已在别的工作树检出时仍然创建。
    /// - Returns: 是否已开始执行。
    @discardableResult
    func addWorktree(at path: String, revision: String, detach: Bool, force: Bool) -> Bool {
        performGit(
            { runner, output in
                try await RepositoryWorktrees(runner: runner)
                    .add(at: path, revision: revision, detach: detach, force: force, onOutput: output.receive)
            },
            title: AppLocalization.text("worktree.add"),
            touchesWorkingCopy: false
        )
    }

    /// 把工作树移到新位置。
    @discardableResult
    func moveWorktree(_ worktree: Worktree, to destination: String) -> Bool {
        performGit(
            { runner, _ in try await RepositoryWorktrees(runner: runner).move(worktree, to: destination) },
            title: AppLocalization.text("worktree.move"),
            touchesWorkingCopy: false,
            available: { $0.canMove(worktree) }
        )
    }

    /// 删除工作树。
    @discardableResult
    func removeWorktree(_ worktree: Worktree, force: Bool) -> Bool {
        performGit(
            { runner, _ in try await RepositoryWorktrees(runner: runner).remove(worktree, force: force) },
            title: AppLocalization.text("worktree.remove"),
            touchesWorkingCopy: false,
            available: { $0.canRemove(worktree) }
        )
    }

    /// 修复工作树之前核对选中的目录：可以修复时为 nil，否则是对话框错误区的说明。
    ///
    /// - Parameters:
    ///   - worktree: 失效的工作树。
    ///   - directory: 选中的目录，仓库所在机器上的绝对路径。
    func repairProblem(of worktree: Worktree, at directory: String) async -> String? {
        guard let runner else {
            return AppLocalization.text("worktree.repair.invalid")
        }

        do {
            try await RepositoryWorktrees(runner: runner).validateRepair(of: worktree, at: directory)
            return nil
        } catch let problem as WorktreeRepairProblem {
            return switch problem {
            case .notNeeded: AppLocalization.text("worktree.repair.notNeeded")
            case .directoryMissing: AppLocalization.text("worktree.repair.missingFolder")
            case .gitFileMissing: AppLocalization.text("worktree.repair.noGitFile")
            case .gitFileUnreadable: AppLocalization.text("worktree.repair.unreadableGitFile")
            case .otherRepository: AppLocalization.text("worktree.repair.otherRepository")
            }
        } catch {
            return AppLocalization.text("worktree.repair.invalid")
        }
    }

    /// 按新位置修复手动移走的工作树。
    @discardableResult
    func repairWorktree(at location: String) -> Bool {
        performGit(
            { runner, _ in try await RepositoryWorktrees(runner: runner).repair(at: location) },
            title: AppLocalization.text("worktree.repair"),
            touchesWorkingCopy: false
        )
    }
}
