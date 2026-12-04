import Darwin
import Foundation
import SpookyDomain

// MARK: - SVN

extension RepositoryClone {
    /// 在本机克隆 SVN，失败或取消时回收本次创建的目标。界面只接收可展示的修订进度。
    func cloneSVN(
        _ layout: SVNCloneLayout,
        at path: String,
        runner: GitRunner,
        started: @Sendable () -> Void,
        onProgress: @escaping @Sendable (Data) -> Void
    ) async throws -> GitCommandResult {
        guard let address = SVNCommand.url(url) else { throw SVNFailure.target }

        let options: [String]
        switch layout {
        case .single:
            options = []

        case .standard:
            options = ["--stdlayout"]

        case .custom(let trunk, let branches, let tags):
            guard !trunk.isEmpty else { throw SVNFailure.target }
            options = [("--trunk=", trunk), ("--branches=", branches), ("--tags=", tags)]
                .compactMap { $0.1.isEmpty ? nil : $0.0 + $0.1 }
        }

        let created = try LocalDirectory.prepare(path)

        do {
            // git-svn 会在已有目录里执行 git init。只接收空目录，克隆先写到同一卷上的临时目录。
            guard try FileManager.default.contentsOfDirectory(atPath: path).isEmpty else {
                throw SVNFailure.destination
            }

            let destination = URL(fileURLWithPath: path).resolvingSymlinksInPath()
            let staging = destination.deletingLastPathComponent().appending(path: ".spooky-svn-" + UUID().uuidString)
            try FileManager.default.createDirectory(at: staging, withIntermediateDirectories: false)
            defer { try? FileManager.default.removeItem(at: staging) }

            try await SVNCommand.requireAvailable(runner)
            started()

            let result = try await SVNCommand.run(
                ["clone", "--prefix=svn/"] + options + ["--", address, staging.path],
                using: runner,
                outputMode: .streamed
            ) {
                if case .standardOutput(let data) = $0 { onProgress(data) }
            }

            // 发布目录时把空目标一次换成完整工作区；目标被其它程序写入时，原子改名会拒绝覆盖。
            try Task.checkCancellation()
            guard rename(staging.path, destination.path) == 0 else {
                throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
            }

            return GitCommandResult(
                arguments: ["svn", "clone"],
                standardOutput: Data(),
                standardError: Data(),
                terminationStatus: result.terminationStatus,
                isCancelled: false
            )
        } catch {
            if created { _ = rmdir(path) }
            throw error
        }
    }
}
