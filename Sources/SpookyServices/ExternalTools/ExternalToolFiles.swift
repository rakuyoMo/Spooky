import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - FileVersion + FFI

extension FileVersion {
    /// 转换为 Rust FFI 文件版本枚举。
    package var ffiValue: FfiFileVersion {
        switch self {
        case .commit(let commit):
            .commit(commit: commit)

        case .head:
            .head

        case .index:
            .index

        case .workingTree:
            .workingTree

        case .blob(let object):
            // swiftformat:disable:next acronyms
            .blob(objectId: object)
        }
    }
}

// MARK: - ComparedFile + FFI

extension ComparedFile {
    /// 转换为 Rust FFI 比较文件记录。
    package var ffiValue: FfiComparedFile {
        FfiComparedFile(path: path, originalPath: originalPath)
    }
}

// MARK: - ExternalToolFiles

/// 把外部比较与合并工具要看的内容放到本机：各版本读取与缓存写入均由 Rust 核心实现，工具只拿到本机路径。
///
/// 本机与服务器仓库走同一条路径；服务器上的工作区文件由 B 上的包装器读取，远端路径不交给本机程序。
public struct ExternalToolFiles: Sendable {
    /// 与仓库会话共用的文件缓存，关闭仓库时随它删除。
    public let cache: RepositoryFileCache

    /// 创建服务，不立即访问仓库。
    public init(cache: RepositoryFileCache) {
        self.cache = cache
    }

    /// 单个文件一侧的本机路径；这一侧没有这个文件时是同名的空文件。
    ///
    /// 本机仓库的工作区文件直接使用原路径，工具里的修改即是工作区的修改；其余版本都写成缓存副本。
    ///
    /// - Parameters:
    ///   - path: 文件在仓库内的路径。
    ///   - version: 读取的版本。
    public func file(_ path: String, at version: FileVersion) async throws -> URL {
        let ffiVersion = version.ffiValue

        let localPath = try await cache.withExternalToolFFI { ffiCache, token in
            try await ffiExternalToolFile(
                cache: ffiCache,
                path: path,
                version: ffiVersion,
                cancelToken: token
            )
        }

        return URL(fileURLWithPath: localPath)
    }

    /// 目录对比的两侧：各是一个以版本名命名的目录，按仓库内的相对路径放入文件；一侧没有的文件不放入。
    ///
    /// - Parameters:
    ///   - files: 参与比较的文件。
    ///   - left: 左侧版本与目录名。
    ///   - right: 右侧版本与目录名。
    public func directories(
        _ files: [ComparedFile],
        left: (version: FileVersion, name: String),
        right: (version: FileVersion, name: String)
    ) async throws -> (left: URL, right: URL) {
        let ffiFiles = files.map(\.ffiValue)
        let ffiLeft = left.version.ffiValue
        let ffiRight = right.version.ffiValue

        let pair = try await cache.withExternalToolFFI { ffiCache, token in
            try await ffiExternalToolDirectories(
                cache: ffiCache,
                files: ffiFiles,
                leftVersion: ffiLeft,
                leftName: left.name,
                rightVersion: ffiRight,
                rightName: right.name,
                cancelToken: token
            )
        }

        return (
            left: URL(fileURLWithPath: pair.left),
            right: URL(fileURLWithPath: pair.right)
        )
    }
}
