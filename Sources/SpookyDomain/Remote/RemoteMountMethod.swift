import Foundation

// MARK: - RemoteMountMethod

/// Spooky 能把服务器仓库挂到本机的方式。
public enum RemoteMountMethod: Sendable, Hashable {
    /// 经 NetFS 挂载服务器已有的 SMB 共享。
    case smb

    /// 用 sshfs 经 SFTP 挂载仓库目录。
    case sshfs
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
            switch self {
            case .smbMount: .smb
            case .sshfsMount: .sshfs
            case .automatic, .chosenFolder: nil
            }
        }
    }

    /// 一条记录的字段名。
    private enum Field {
        /// 方式的原始值。
        static let method = "method"

        /// SMB 记下的共享。
        static let share = "share"

        /// sshfs 挂载到的文件夹或指定的文件夹。
        static let folder = "folder"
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

    /// 写进持久化端口的一条记录：方式与它带的共享或文件夹。
    private var record: [String: String] {
        var record = [Field.method: method.rawValue]

        switch self {
        case .smbMount(let share):
            record[Field.share] = share?.absoluteString

        case .sshfsMount(let folder), .chosenFolder(let folder):
            record[Field.folder] = folder.path

        case .automatic:
            break
        }

        return record
    }

    /// 从持久化记录读出本机位置；方式无法识别或缺少文件夹时为 nil。
    private init?(record: [String: String]) {
        let folder = record[Field.folder].map { URL(filePath: $0) }

        switch record[Field.method].flatMap(Method.init(rawValue:)) {
        case .automatic:
            self = .automatic

        case .smbMount:
            self = .smbMount(share: record[Field.share].flatMap(URL.init(string:)))

        case .sshfsMount:
            guard let folder else { return nil }
            self = .sshfsMount(folder: folder)

        case .chosenFolder:
            guard let folder else { return nil }
            self = .chosenFolder(folder)

        case nil:
            return nil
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
        let id = repository.displayPath

        if let record = persistence.nestedStringDictionary(forKey: key)?[id] {
            return Self(record: record) ?? .automatic
        }

        var legacy = persistence.stringDictionary(forKey: legacyKey) ?? [:]

        guard let path = legacy.removeValue(forKey: id) else {
            return .automatic
        }

        let location = Self.chosenFolder(URL(filePath: path))
        store(location, for: repository, persistence: persistence)

        // 旧键里的记录迁移完后删掉整个键
        if legacy.isEmpty {
            persistence.removeObject(forKey: legacyKey)
        } else {
            persistence.set(legacy, forKey: legacyKey)
        }

        return location
    }

    /// 记下这个服务器仓库的本机位置；自动查找是默认，记作删掉这一项。
    ///
    /// - Parameters:
    ///   - location: 本机位置。
    ///   - repository: 服务器仓库。
    ///   - persistence: 存放记录的持久化端口。
    public static func store(_ location: Self, for repository: RepositoryLocation, persistence: any PersistencePort) {
        var records = persistence.nestedStringDictionary(forKey: key) ?? [:]
        records[repository.displayPath] = location == .automatic ? nil : location.record
        persistence.set(records, forKey: key)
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

    /// 解析 `for-each-ref --format=%(refname)%00%(objectname)` 的输出：每行一个引用名、NUL、对象标识。
    package static func parseReferences(_ data: Data) throws -> [String: String] {
        var references: [String: String] = [:]

        for line in data.split(separator: 10) {
            let fields = line.split(separator: 0, omittingEmptySubsequences: false)
            let object = fields.count == 2 ? String(decoding: fields[1], as: UTF8.self) : ""

            guard fields.count == 2, !fields[0].isEmpty, GitObjectID.isValid(object) else {
                throw RepositoryReadError.malformedOutput("for-each-ref")
            }

            references[String(decoding: fields[0], as: UTF8.self)] = object
        }

        return references
    }
}
