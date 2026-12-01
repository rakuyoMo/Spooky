import Foundation
import SpookyKit

// MARK: - LFSTransfer

/// LFS 对象的三种传输：Repository › LFS 菜单与传输对话框共用。
enum LFSTransfer {
    /// 只下载当前检出需要的对象。
    case fetch

    /// 下载对象并把工作区里的指针换成内容。
    case pull

    /// 上传本地分支与标签用到的对象。
    case push

    /// Activity 记录的标题。
    var title: String {
        switch self {
        case .fetch: AppLocalization.text("lfs.fetch")
        case .pull: AppLocalization.text("lfs.pull")
        case .push: AppLocalization.text("lfs.push")
        }
    }

    /// Activity 记录的传输方向。
    var activityTransfer: ActivityTransfer {
        switch self {
        case .fetch: .fetch
        case .pull: .pull
        case .push: .push
        }
    }
}

// MARK: - Availability

extension RepositorySession {
    /// 能否把这些文件交给 LFS 逐个跟踪：仓库启用了 Git LFS，至少一个文件，且不含目录。
    ///
    /// - Parameters:
    ///   - entries: 作用的条目。
    ///   - lfsEnabled: 仓库是否启用了 Git LFS，由 ``isLFSEnabled()`` 读出。
    func canTrackLFS(_ entries: [StatusEntry], lfsEnabled: Bool) -> Bool {
        lfsEnabled && canWriteFiles && !entries.isEmpty && !entries.contains { $0.path.hasSuffix("/") }
    }

    /// 仓库是否启用了 Git LFS，判断与仓库设置的 Git LFS 段相同；不在轮询里读取，打开 LFS 菜单时读一次。
    ///
    /// 没有仓库、读取失败或读取期间换了仓库时为 false。
    func isLFSEnabled() async -> Bool {
        guard let runner else { return false }

        let request = generation
        let enabled = (try? await RepositoryLFS(runner: runner).isEnabled()) ?? false

        return generation == request && enabled
    }

    /// 按所选文件的扩展名跟踪时写入的规则，如 `*.psd`；目录与没有扩展名的文件不产生规则。
    func lfsTypePatterns(for entries: [StatusEntry]) -> [String] {
        var patterns: [String] = []

        for entry in entries where !entry.path.hasSuffix("/") {
            let suffix = WorkingCopyOperations.pathExtension(of: WorkingCopyFileList.fileName(of: entry.path))

            if !suffix.isEmpty, !patterns.contains("*." + suffix) {
                patterns.append("*." + suffix)
            }
        }

        return patterns
    }
}

// MARK: - Actions

extension RepositorySession {
    /// 在仓库本地启用 Git LFS：登记过滤器并装上钩子。
    func enableLFS() {
        performGit(
            { runner, _ in try await RepositoryLFS(runner: runner).install() },
            title: AppLocalization.text("lfs.enable"),
            undo: .enablingLFS
        )
    }

    /// 按当前版本的 Git LFS 更新仓库里的钩子。
    func updateLFS() {
        performGit(
            { runner, _ in try await RepositoryLFS(runner: runner).update() },
            title: AppLocalization.text("lfs.update")
        )
    }

    /// 把路径模式交给 Git LFS 跟踪；`.gitattributes` 的改动留在工作区，与其它改动一起提交。
    ///
    /// - Returns: 是否已开始执行。
    @discardableResult
    func trackLFS(_ patterns: [String]) -> Bool {
        performGit(
            { runner, _ in try await RepositoryLFS(runner: runner).track(patterns) },
            title: AppLocalization.text("lfs.track"),
            undo: .reversible
        )
    }

    /// 只跟踪这几个文件，路径里的通配符按字面值写入。
    func trackLFS(_ entries: [StatusEntry]) {
        let paths = entries.map(\.path)

        performGit(
            { runner, _ in try await RepositoryLFS(runner: runner).track(files: paths) },
            title: AppLocalization.text("lfs.track"),
            undo: .reversible
        )
    }

    /// 确认后从 `.gitattributes` 去掉一条规则，已经存进 LFS 的文件保持原样。
    func untrackLFS(_ pattern: String) {
        let title = AppLocalization.text("lfs.remove.title")

        onConfirm?(ConfirmationRequest(
            title: title,
            message: AppLocalization.text("lfs.remove.message", pattern),
            submitTitle: AppLocalization.text("lfs.remove")
        ) { [weak self] in
            self?.performGit(
                { runner, _ in try await RepositoryLFS(runner: runner).untrack([pattern]) },
                title: title,
                undo: .reversible
            )
        })
    }

    /// 与远端之间传输 LFS 对象，进度写进 Activity；与获取、拉取、推送一样不进撤销记录。
    ///
    /// - Returns: 是否已开始执行。
    @discardableResult
    func transferLFS(_ transfer: LFSTransfer, remote: String) -> Bool {
        performGit(
            { runner, output in
                let lfs = RepositoryLFS(runner: runner)

                switch transfer {
                case .fetch: try await lfs.fetch(from: remote, onOutput: output.receive)
                case .pull: try await lfs.pull(from: remote, onOutput: output.receive)
                case .push: try await lfs.push(to: remote, onOutput: output.receive)
                }
            },
            title: transfer.title,
            target: ActivityTarget(transfer: transfer.activityTransfer, remote: remote, refspec: nil),
            touchesWorkingCopy: false,
            undo: .unrecorded
        )
    }
}
