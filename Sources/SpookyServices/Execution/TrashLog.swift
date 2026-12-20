import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - TrashLog

/// 一次写操作里移进废纸篓的项，按移进的先后排列；由写操作的执行器收集，撤销时据此移回。
public final class TrashLog: Sendable {
    /// 底层跨平台 Rust FFI 废纸篓记录对象。
    package let ffi: FfiTrashLog

    /// 按移进废纸篓的先后排列的全部项。
    public var items: [TrashedItem] {
        ffi.items().map(TrashedItem.init(ffi:))
    }

    /// 创建空的记录。
    public init() {
        ffi = FfiTrashLog()
    }

    /// 记下新移进废纸篓的项。
    package func append(_ items: [TrashedItem]) {
        ffi.append(items: items.map(\.ffiValue))
    }
}

// MARK: - FFI Conversions

extension TrashedItem {
    /// 转换为 Rust FFI 废纸篓项记录。
    package var ffiValue: FfiTrashedItem {
        FfiTrashedItem(path: path, location: location)
    }

    /// 从 Rust FFI 废纸篓项记录构造领域模型。
    package init(ffi item: FfiTrashedItem) {
        self.init(path: item.path, location: item.location)
    }
}

extension RepositoryTrashResult {
    /// 从 Rust FFI 仓库废纸篓结果构造领域模型。
    package init(ffi result: FfiRepositoryTrashResult) {
        switch result {
        case .moved:
            self = .moved

        case .missing:
            self = .missing

        case .protected:
            self = .protected
        }
    }
}
