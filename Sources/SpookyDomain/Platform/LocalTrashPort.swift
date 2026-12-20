// MARK: - TrashedItem

/// 移进废纸篓的一项：原来的位置与它在废纸篓里的位置，撤销时据此移回原处。
public struct TrashedItem: Sendable, Equatable {
    /// 原来的绝对路径，在工作区所在的机器上。
    public let path: String

    /// 在废纸篓里的绝对路径；废纸篓命令不报告位置时为 nil，这一项不能由 Spooky 移回。
    public let location: String?

    /// 记下移进废纸篓的一项。
    ///
    /// - Parameters:
    ///   - path: 原来的绝对路径。
    ///   - location: 在废纸篓里的绝对路径；不知道时为 nil。
    public init(path: String, location: String?) {
        self.path = path
        self.location = location
    }
}

// MARK: - RepositoryTrashResult

/// 把整个仓库目录移进废纸篓的结果。
public enum RepositoryTrashResult: Sendable, Equatable {
    /// 已移进废纸篓。
    case moved

    /// 目录已不存在，跳过。
    case missing

    /// 是家目录、它的上级目录，或是卷、挂载点的顶层，没有移动。
    case protected
}

// MARK: - LocalTrashPort

/// 本机废纸篓访问端口，由各平台适配层实现。
public protocol LocalTrashPort: Sendable {
    /// 把本机文件或目录移进废纸篓，返回与输入路径一一对应的转移记录。
    func moveToTrash(_ paths: [String]) throws -> [TrashedItem]

    /// 把废纸篓里的项移回原处；缺少的上级目录由实现一并建出。
    func putBack(_ items: [TrashedItem]) throws
}

// MARK: - NoopLocalTrashPort

/// 未注入废纸篓实现时使用的空端口：所有操作均报废纸篓不可用。
public struct NoopLocalTrashPort: LocalTrashPort {
    /// 创建空端口实例。
    public init() { }

    /// 报告本机废纸篓不可用。
    public func moveToTrash(_: [String]) throws -> [TrashedItem] {
        throw RepositoryFileError.trashUnavailable
    }

    /// 报告本机废纸篓不可用。
    public func putBack(_: [TrashedItem]) throws {
        throw RepositoryFileError.trashUnavailable
    }
}
