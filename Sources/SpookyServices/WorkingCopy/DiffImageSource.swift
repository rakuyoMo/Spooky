import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - DiffImageSideContent

/// 图片 Diff 单侧的读取结果：原始图片字节，或尚未下载到仓库所在机器的 Git LFS 对象。
public enum DiffImageSideContent: Sendable, Equatable {
    /// 可供解码的原始图片字节。
    case data(Data)

    /// 对应的 Git LFS 对象未下载或大小不匹配，保留指针元数据以便界面说明。
    case missingLFSObject(LFSPointer)

    /// 从 Rust FFI 图片单侧读取结果构造模型。
    package init?(ffi side: FfiDiffImageSideContent) {
        switch side {
        case .data(let data):
            self = .data(data)

        case .missingLfsObject(let pointer):
            guard
                let size = Int64(exactly: pointer.size),
                let mapped = LFSPointer(oid: pointer.oid, size: size)
            else {
                return nil
            }

            self = .missingLFSObject(mapped)
        }
    }
}

// MARK: - DiffImageContents

/// 图片 Diff 旧、新两侧的读取结果，新增或删除时缺失的一侧为空。
public struct DiffImageContents: Sendable, Equatable {
    /// 旧侧内容。
    public let old: DiffImageSideContent?

    /// 新侧内容。
    public let new: DiffImageSideContent?

    /// 创建两侧图片内容。
    ///
    /// - Parameters:
    ///   - old: 旧侧内容。
    ///   - new: 新侧内容。
    public init(old: DiffImageSideContent?, new: DiffImageSideContent?) {
        self.old = old
        self.new = new
    }

    /// 从 Rust FFI 图片两侧读取结果构造模型。
    package init(ffi contents: FfiDiffImageContents) {
        self.init(
            old: contents.old.flatMap(DiffImageSideContent.init(ffi:)),
            new: contents.new.flatMap(DiffImageSideContent.init(ffi:))
        )
    }
}

// MARK: - DiffImageSource

/// 图片 Diff 两侧的原始字节读取服务，经 Rust 核心统一处理对象库、工作区文件与 Git LFS 对象存储。
public struct DiffImageSource: Sendable {
    /// 本机或服务器执行器。
    public let runner: GitRunner

    /// 创建读取服务，不立即访问磁盘或网络。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 读取一个文件段两侧的图片内容；遇 Git LFS 指针时自动从本地或服务器 LFS 对象目录读取真实对象。
    ///
    /// - Parameters:
    ///   - file: 带 `index` 头的文件段，新增与删除的一侧为空。
    ///   - path: 仓库内的相对路径，读取工作区版本时使用。
    ///   - newFromWorkingTree: 新的一侧是工作区文件，即工作区相对暂存区的 Diff。
    /// - Returns: 旧、新两侧的读取结果；不存在的一侧为空。
    public func contents(
        of file: DiffFile,
        path: String,
        newFromWorkingTree: Bool
    ) async throws -> DiffImageContents {
        let pointers = file.lfsPointers
        let ids = file.objectIDs

        let request = FfiDiffImageRequest(
            path: path,
            newFromWorkingTree: newFromWorkingTree,
            isAdded: file.addedMode != nil,
            isDeleted: file.deletedMode != nil,

            // swiftformat:disable:next acronyms
            oldObjectId: ids.old,

            // swiftformat:disable:next acronyms
            newObjectId: ids.new,
            lfsPointerOld: pointers?.old?.ffiValue,
            lfsPointerNew: pointers?.new?.ffiValue
        )

        let ffiContents = try await WorkingCopyOperations(runner: runner).withWorkingCopyFFI { token in
            try await workingCopyDiffImageContents(
                runner: runner.ffi,
                request: request,
                cancelToken: token
            )
        }

        return DiffImageContents(ffi: ffiContents)
    }
}

// MARK: - LFSPointer + FFI

extension LFSPointer {
    /// 转换为 Rust FFI Git LFS 指针记录。
    package var ffiValue: FfiLfsPointer {
        FfiLfsPointer(oid: oid, size: UInt64(max(0, size)))
    }
}
