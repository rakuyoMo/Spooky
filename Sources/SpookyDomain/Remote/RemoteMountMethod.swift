import Foundation
import SpookyCoreBindings

// MARK: - RemoteMountMethod

/// Spooky 能把服务器仓库挂到本机的方式。
public enum RemoteMountMethod: Sendable, Hashable {
    /// 经 NetFS 挂载服务器已有的 SMB 共享。
    case smb

    /// 用 sshfs 经 SFTP 挂载仓库目录。
    case sshfs
}

extension RemoteMountMethod {
    /// 转换为 Rust FFI 挂载方式枚举。
    package var ffiValue: FfiRemoteMountMethod {
        switch self {
        case .smb: .smb
        case .sshfs: .sshfs
        }
    }

    /// 从 Rust FFI 挂载方式枚举构造领域模型。
    package init(ffi method: FfiRemoteMountMethod) {
        switch method {
        case .smb: self = .smb
        case .sshfs: self = .sshfs
        }
    }
}

// MARK: - ServerLocalLocation

/// 服务器仓库目录在本机的位置确定方式：自动查找、经 SMB 或 sshfs 挂载，或指定文件夹。
///
/// 按仓库记在持久化端口里，全部窗口共用，不写进服务器的 Git 配置；仓库目录以外的工作树照旧各自自动查找。
public enum ServerLocalLocation: Equatable, Sendable {
    /// 在本机已挂载的网络卷里找。
    case automatic

    /// 位置按自动查找的办法找；没挂着时由 Spooky 挂上记下的共享。
    ///
    /// `share` 是上次挂上后所在卷的重新挂载地址，不含密码；还没有挂上过时为 nil。
    case smbMount(share: URL?)

    /// 由 Spooky 用 sshfs 把仓库目录挂到这个本机文件夹，位置就是它。
    case sshfsMount(folder: URL)

    /// 手动指定的本机文件夹。
    case chosenFolder(URL)

    /// 本机位置的方式，不带各自的数据。
    public enum Method: String, CaseIterable, Sendable {
        /// 自动查找。
        case automatic

        /// SMB 挂载。
        case smbMount

        /// sshfs 挂载。
        case sshfsMount

        /// 指定文件夹。
        case chosenFolder

        /// 由 Spooky 挂载的方式对应的挂载办法；其余方式为 nil。
        public var mounting: RemoteMountMethod? {
            ffiServerLocalLocationMethodMounting(method: ffiValue).map(RemoteMountMethod.init(ffi:))
        }

        /// 转换为 Rust FFI 本机位置方式枚举。
        package var ffiValue: FfiServerLocalLocationMethod {
            switch self {
            case .automatic: .automatic
            case .smbMount: .smbMount
            case .sshfsMount: .sshfsMount
            case .chosenFolder: .chosenFolder
            }
        }
    }

    /// 按仓库记下整条本机位置的持久化键，值以仓库的显示路径（`<别名>:<路径>`）为键。
    public static let key = "serverLocalLocations"

    /// 只记手动指定文件夹的旧持久化键，值以仓库的显示路径为键、本机路径为值；读到时迁移进 ``key``。
    public static let legacyKey = "serverLocalFolders"

    /// 这条本机位置的方式。
    public var method: Method {
        switch self {
        case .automatic: .automatic
        case .smbMount: .smbMount
        case .sshfsMount: .sshfsMount
        case .chosenFolder: .chosenFolder
        }
    }

    /// 方式带的本机文件夹：sshfs 挂载到的文件夹或指定的文件夹；其余方式为 nil。
    public var folder: URL? {
        switch self {
        case .sshfsMount(let folder), .chosenFolder(let folder): folder
        case .automatic, .smbMount: nil
        }
    }

    /// 转换为 Rust FFI 本机位置枚举。
    package var ffiValue: FfiServerLocalLocation {
        switch self {
        case .automatic:
            .automatic

        case .smbMount(let share):
            .smbMount(share: share?.absoluteString)

        case .sshfsMount(let folder):
            .sshfsMount(folder: folder.path)

        case .chosenFolder(let folder):
            .chosenFolder(folder: folder.path)
        }
    }

    /// 从 Rust FFI 本机位置枚举构造领域模型。
    package init(ffi location: FfiServerLocalLocation) {
        switch location {
        case .automatic:
            self = .automatic

        case .smbMount(let share):
            self = .smbMount(share: share.flatMap(URL.init(string:)))

        case .sshfsMount(let folder):
            self = .sshfsMount(folder: URL(filePath: folder))

        case .chosenFolder(let folder):
            self = .chosenFolder(URL(filePath: folder))
        }
    }

    /// 这个服务器仓库记下的本机位置；没有记录时是自动查找。
    ///
    /// 只在旧键里手动指定过文件夹的仓库读作指定文件夹，同时写进新键、删掉旧键里的这一项。
    ///
    /// - Parameters:
    ///   - repository: 服务器仓库。
    ///   - persistence: 存放记录的持久化端口。
    public static func stored(for repository: RepositoryLocation, persistence: any PersistencePort) -> Self {
        let ffiLocation =
            if let fileStore = persistence as? FilePersistenceStore {
                ffiServerLocalLocationStoredInFile(
                    repository: engineLocation(repository),
                    persistence: fileStore.ffi
                )
            } else {
                ffiServerLocalLocationStored(
                    repository: engineLocation(repository),
                    persistence: PersistencePortBridge(persistence: persistence)
                )
            }

        return Self(ffi: ffiLocation)
    }

    /// 记下这个服务器仓库的本机位置；自动查找是默认，记作删掉这一项。
    ///
    /// - Parameters:
    ///   - location: 本机位置。
    ///   - repository: 服务器仓库。
    ///   - persistence: 存放记录的持久化端口。
    public static func store(_ location: Self, for repository: RepositoryLocation, persistence: any PersistencePort) {
        if let fileStore = persistence as? FilePersistenceStore {
            ffiServerLocalLocationStoreInFile(
                location: location.ffiValue,
                repository: engineLocation(repository),
                persistence: fileStore.ffi
            )
            fileStore.notifyDidWrite()
        } else {
            ffiServerLocalLocationStore(
                location: location.ffiValue,
                repository: engineLocation(repository),
                persistence: PersistencePortBridge(persistence: persistence)
            )
        }
    }

    /// 将领域层仓库位置转换为引擎 FFI 仓库位置。
    private static func engineLocation(_ repository: RepositoryLocation) -> FfiEngineRepositoryLocation {
        switch repository {
        case .local(let path): .local(path: path)
        case .remote(let host, let path): .remote(host: host, path: path)
        }
    }
}

// MARK: - RemoteRecoverySnapshot

/// 写操作中断后重新读取的仓库事实，不推测原命令是否成功。
public struct RemoteRecoverySnapshot: Sendable, Equatable {
    /// 当前分支及工作区的完整状态。
    public let status: WorkingCopyStatus

    /// 外部进程是否仍持有暂存区锁。
    public let indexLocked: Bool

    /// 是否有合并尚未结束。
    public let merging: Bool

    /// 是否有变基尚未结束。
    public let rebasing: Bool

    /// 完成核对的时间，界面只采用晚于写入中断的核对结果。
    public let checkedAt: Date

    /// 远端跟踪分支的完整引用名与提交，用来核对获取与推送是否已经改动它们。
    public var remoteReferences: [String: String]

    /// 构造远端重连核对快照。
    public init(
        status: WorkingCopyStatus,
        indexLocked: Bool,
        merging: Bool,
        rebasing: Bool,
        checkedAt: Date,
        remoteReferences: [String: String] = [:]
    ) {
        self.status = status
        self.indexLocked = indexLocked
        self.merging = merging
        self.rebasing = rebasing
        self.checkedAt = checkedAt
        self.remoteReferences = remoteReferences
    }
}
