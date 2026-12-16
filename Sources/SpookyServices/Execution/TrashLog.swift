import Foundation
import SpookyCoreBindings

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

// MARK: - TrashLog

/// 一次写操作里移进废纸篓的项，按移进的先后排列；由写操作的执行器收集，撤销时据此移回。
public final class TrashLog: Sendable {
    /// 底层跨平台 Rust FFI 废纸篓记录对象。
    package let ffi: FfiTrashLog

    /// 按移进废纸篓的先后排列的全部项。
    public var items: [TrashedItem] {
        ffi.items().map { TrashedItem(path: $0.path, location: $0.location) }
    }

    /// 创建空的记录。
    public init() {
        ffi = FfiTrashLog()
    }

    /// 记下新移进废纸篓的项。
    package func append(_ items: [TrashedItem]) {
        ffi.append(items: items.map { FfiTrashedItem(path: $0.path, location: $0.location) })
    }
}
