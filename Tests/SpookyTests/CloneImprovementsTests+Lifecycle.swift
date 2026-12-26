import Foundation
import SpookyDomain
import Synchronization
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - Lifecycle

extension CloneImprovementsTests {
    /// 真机 `git clone` + `ProcessGate`：克隆进行时不触发详情加载也不误标缺失；
    /// 重建仓库管理控制器时同样遵守该规则；克隆完成后自动加载正确的分支与改动数。
    @Test("初次克隆期间不提前加载详情，完成后自动加载正确详情")
    func cloneSkipsDetailUntilFinishedAndLoadsAfterward() async throws {
        let root = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: root) }

        let (source, branch) = try await Self.makeCommittedSource(in: root)
        let gate = try ProcessGate(in: root, name: "clone")
        defer { gate.release() }

        let wrapper = try Self.writeCloneGatedGitWrapper(in: root, gate: gate)
        let bookmarks = RepositoryBookmarks(persistence: InMemoryPersistence())
        let coordinator = SpookyApplicationController(
            bookmarks: bookmarks,
            recentDocuments: .ignoring,
            fileWatcher: NoopFileWatcher()
        )
        coordinator.engine.transport.localSettings = LocalExecutionSettings(gitExecutable: wrapper.path)

        let window = coordinator.makeWindow()
        defer { Self.closeWindows(in: coordinator) }

        let destination = RepositoryLocation.local(path: root.appending(path: "cloned").path)
        let clone = RepositoryClone(url: source.path, destination: destination)

        try gate.arm()
        let activity = coordinator.clones.start(clone)
        await gate.arrival()

        let bookmark = try #require(coordinator.bookmarks.bookmark(for: destination))
        let initialManager = try #require(window.repositoryManager)
        initialManager.selection = [bookmark.id]

        #expect(initialManager.detailLocation == destination)
        #expect(initialManager.detailState == nil)
        #expect(!coordinator.bookmarks.isMissing(destination))

        // 模拟从其它视图回到仓库管理（session.selectedRecentLocation 已指向未完成克隆）：
        // RepositoryManagerController.init 在 updateDetail() 之前已拿到 coordinator，同样不得提前读取
        window.showRepositories()
        let recreatedManager = try #require(window.repositoryManager)

        #expect(recreatedManager.detailLocation == destination)
        #expect(recreatedManager.detailState == nil)
        #expect(!coordinator.bookmarks.isMissing(destination))

        // 放行真实 git clone 并等待克隆与详情读取全部完成
        gate.release()
        await until { activity.isFinished }

        await until {
            if case .loaded = recreatedManager.detailState { true } else { false }
        }

        if case .loaded(let summary, let changedFiles) = recreatedManager.detailState {
            #expect(summary.branch == branch)
            #expect(changedFiles == 0)
        } else {
            Issue.record("预期详情状态应为 .loaded")
        }

        #expect(!coordinator.bookmarks.isMissing(destination))
    }

    /// 远端克隆完成后的挂载配置持久化与调度：
    /// 1. 立即写入 `ServerLocalLocation`；
    /// 2. 窗口正全屏显示该克隆的进度页时，不提前创建 `cloneMountTasks`；
    /// 3. 已有窗口打开着该远端仓库时，直接通过该会话以 `interactive: true` 触发且仅触发一次挂载，不另建 `cloneMountTasks`。
    @Test("远端克隆完成后挂载配置持久化与立即挂载调度")
    func remoteCloneFinishedPersistenceAndMountScheduling() async throws {
        let persistence = InMemoryPersistence()
        let coordinator = SpookyApplicationController(
            bookmarks: RepositoryBookmarks(persistence: persistence),
            recentDocuments: .ignoring,
            fileWatcher: NoopFileWatcher()
        )
        let remoteLocation = RepositoryLocation.remote(host: "staging", path: "/srv/team/app")
        let clone = RepositoryClone(url: "ssh://staging/srv/team/app.git", destination: remoteLocation)
        let activity = CloneActivity(clone: clone, localLocation: .smbMount(share: nil))

        // 场景 A：全屏显示克隆进度页时，立即持久化挂载配置，但不提前创建后台挂载任务
        let progressSession = RepositorySession(
            loadStatus: { _ in throw CancellationError() },
            engine: coordinator.engine
        )
        let progressWindow = coordinator.makeWindow(session: progressSession)
        defer { Self.closeWindows(in: coordinator) }

        progressWindow.showCloneProgress(activity)
        #expect(progressWindow.cloneProgressActivity === activity)

        coordinator.handleFinishedClone(activity)

        #expect(
            ServerLocalLocation.stored(for: remoteLocation, persistence: coordinator.engine.persistence)
                == .smbMount(share: nil)
        )
        #expect(coordinator.cloneMountTasks[remoteLocation] == nil)

        // 场景 B：已有窗口打开着该远端仓库时，直接调用会话挂载且仅触发一次 interactive: true
        let calls = Mutex<[String]>([])
        let openSession = RepositorySession(
            loadStatus: { _ in throw CancellationError() },
            engine: coordinator.engine
        )
        openSession.mounts.makeLocator = { _ in RemoteMountLocator(volumes: { [] }) }
        openSession.mounts.mounter = RemoteMounter(
            methods: { _ in [.smb] },
            mountSMB: { _, _, allowsInteraction in
                calls.withLock { $0.append("smb \(allowsInteraction)") }
                return .failure(.smb(status: 2))
            },
            mountSSHFS: { _, _, _, _ in .failure(.sshfs(status: 1, standardError: "")) }
        )

        progressWindow.showRepositories()

        let openWindow = coordinator.makeWindow(session: openSession)
        openWindow.display(remoteLocation)

        coordinator.handleFinishedClone(activity)

        await until { calls.withLock { $0 }.count == 1 && openSession.mounts.failure != nil }

        #expect(calls.withLock { $0 } == ["smb true"])
        #expect(coordinator.cloneMountTasks[remoteLocation] == nil)
        #expect(
            ServerLocalLocation.stored(for: remoteLocation, persistence: coordinator.engine.persistence)
                == .smbMount(share: nil)
        )
    }
}

// MARK: - Helpers

extension CloneImprovementsTests {
    /// 建立带一次提交的本机源仓库并返回仓库目录与当前分支名。
    private static func makeCommittedSource(in root: URL) async throws -> (URL, String) {
        let source = root.appending(path: "source", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: source, withIntermediateDirectories: true)
        let sourceRunner = try await FileViewsTests.initializeRepository(at: .local(path: source.path))
        try Data("hello\n".utf8).write(to: source.appending(path: "README.md"))
        _ = try await sourceRunner.run(["add", "--all"])
        _ = try await sourceRunner.run(["commit", "-q", "-m", "Initial commit"])
        let branchOutput = try await sourceRunner.run(["symbolic-ref", "--short", "HEAD"])
        let branch = String(decoding: branchOutput, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)

        return (source, branch)
    }

    /// 写入只拦截 `git clone` 子命令并停在 `ProcessGate` 上的隔离 Git 包装脚本。
    private static func writeCloneGatedGitWrapper(in root: URL, gate: ProcessGate) throws -> URL {
        let wrapper = root.appending(path: "git-wrapper")
        let script = """
            #!/bin/sh
            set -eu
            export GIT_CONFIG_GLOBAL=/dev/null
            export GIT_CONFIG_SYSTEM=/dev/null
            export GIT_CONFIG_NOSYSTEM=1
            is_clone=0
            for arg in "$@"; do
                if [ "$arg" = "--" ]; then break; fi
                if [ "$arg" = "clone" ]; then is_clone=1; break; fi
            done
            if [ "$is_clone" -eq 1 ] && \(gate.armed); then
                if \(gate.claim); then
                    \(gate.hold)
                fi
            fi
            exec /usr/bin/git "$@"

            """
        try Data(script.utf8).write(to: wrapper)
        try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: wrapper.path)
        return wrapper
    }

    /// 关闭协调器持有的全部测试窗口及其会话。
    private static func closeWindows(in coordinator: SpookyApplicationController) {
        for item in coordinator.windows {
            item.session.close()
            item.window?.close()
        }
    }
}
