import Foundation
import SpookyDomain
import Synchronization
import Testing
import TestSupport

@testable import Spooky
@testable import SpookyMacAdapters

// MARK: - AddRemoteMountChoiceTests

/// 添加服务器仓库的挂载选项：主机别名为空时不检测，点开时按别名检测一次，改别名回到不挂载、检测作废；
/// 选 sshfs 要选了能用的文件夹才能提交；仓库打开后记下所选方式并允许询问地挂载，失败只记下原因。
@MainActor
@Suite("添加服务器仓库的挂载选项")
struct AddRemoteMountChoiceTests {

    /// 仓库打开后本机位置记为所选的方式并允许询问地挂载；失败不影响仓库，只记下原因，sshfs 的文件夹不标成能用。
    @Test("仓库打开后记下所选方式并挂载，失败只记原因")
    func mountAfterAdding() async throws {
        let directory = try FileViewsTests.temporaryDirectory()
        defer { try? FileManager.default.removeItem(at: directory) }

        let session = RepositorySession(
            loadStatus: { _ in throw CancellationError() },
            engine: SpookyEngine(
                persistence: InMemoryPersistence(),
                fileWatcher: NoopFileWatcher(),
                volumeObserver: NoopVolumeObserver()
            )
        )
        defer { session.close() }

        let asks = Mutex<[String]>([])

        session.mounts.makeLocator = { _ in RemoteMountLocator(volumes: { [] }) }
        session.mounts.mounter = RemoteMounter(
            methods: { _ in [.smb, .sshfs] },
            mountSMB: { _, _, allowsInteraction in
                asks.withLock { $0.append("smb \(allowsInteraction)") }
                return .failure(.smb(status: 2))
            },
            mountSSHFS: { _, _, _, handler in
                asks.withLock { $0.append("sshfs \(handler != nil)") }
                return .failure(.sshfs(status: 1, standardError: "read: Connection reset by peer"))
            }
        )

        let location = RepositoryLocation.remote(host: "spooky-test", path: "/srv/repo")
        session.display(location)

        // SMB：允许询问，失败只记下原因
        session.mountAddedRepository(.smbMount(share: nil))
        await until { session.mounts.failure != nil }

        #expect(asks.withLock { $0 } == ["smb true"])
        #expect(session.repository == location)
        #expect(session.mounts.status == .failed(LocalLocationFailure(.smb(status: 2))))
        #expect(ServerLocalLocation.stored(for: location, persistence: session.mounts.persistence) == .smbMount(share: nil))

        // sshfs：记下方式，文件夹没挂上时不能用
        let folder = directory.appending(path: "mnt")
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)

        session.mountAddedRepository(.sshfsMount(folder: folder))
        await until { asks.withLock { $0 }.count == 2 && session.mounts.failure != nil }

        #expect(asks.withLock { $0 } == ["smb true", "sshfs true"])
        #expect(!session.mounts.isFolderAvailable)
        #expect(
            ServerLocalLocation.stored(for: location, persistence: session.mounts.persistence)
                == .sshfsMount(folder: folder)
        )
    }

}
