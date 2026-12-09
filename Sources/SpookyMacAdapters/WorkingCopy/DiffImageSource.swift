import Foundation
import SpookyDomain

// MARK: - DiffImageSideContent

/// 图片 Diff 单侧的读取结果：原始图片字节，或尚未下载到仓库所在机器的 Git LFS 对象。
public enum DiffImageSideContent: Sendable, Equatable {
    /// 可供解码的原始图片字节。
    case data(Data)

    /// 对应的 Git LFS 对象未下载或大小不匹配，保留指针元数据以便界面说明。
    case missingLFSObject(LFSPointer)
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
}

// MARK: - DiffImageSource

/// 图片 Diff 两侧的原始字节：对象库里的版本按对象哈希读取，工作区版本读取工作区所在机器上的文件，
/// Git LFS 指针自动从仓库的 LFS 对象存储目录读取真实对象。
///
/// 服务器仓库的对象经 Git 输出取回，工作区与 LFS 对象文件由包装器取回；单侧内容受 256 MiB 的读取上限约束。
public struct DiffImageSource: Sendable {
    /// 单侧在解析 LFS 对象之前的中间来源。
    private enum SideSource {
        /// 这一侧不存在。
        case absent

        /// 已拿到非指针的原始字节。
        case data(Data)

        /// 这一侧是 Git LFS 指针，需从 LFS 对象存储读取真实内容。
        case pointer(LFSPointer)
    }

    /// 读取自定义 `lfs.storage` 配置时的键名正则。
    private static let storageConfigPattern = #"^lfs\.storage$"#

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

        // 先确定旧侧来源：已知指针 Diff 时跳过对象库读取，普通或混合迁移 Diff 读取对象并检测指针。
        let oldSource = try await resolveOldSource(file: file, pointers: pointers, objectID: ids.old)

        // 再确定新侧来源：工作区侧直接读磁盘文件，其余与旧侧相同。
        let newSource = try await resolveNewSource(
            file: file,
            path: path,
            newFromWorkingTree: newFromWorkingTree,
            pointers: pointers,
            objectID: ids.new
        )

        // 若任一侧是 LFS 指针，一次性批量读取所需的 LFS 对象，减少服务器往返。
        let objects = try await readLFSObjects(for: [oldSource, newSource])

        return DiffImageContents(
            old: finalize(oldSource, objects: objects),
            new: finalize(newSource, objects: objects)
        )
    }
}

// MARK: - Private

extension DiffImageSource {
    /// 判断已读字节是否为 Git LFS 指针。
    private static func source(for data: Data) -> SideSource {
        if let pointer = LFSPointer.parse(data) {
            return .pointer(pointer)
        }

        return .data(data)
    }

    /// 去掉目录路径末尾多余的斜杠，保留根路径 `/` 本身。
    private static func trimTrailingSlash(_ path: String) -> String {
        var result = path

        while result.count > 1, result.hasSuffix("/") {
            result.removeLast()
        }

        return result
    }

    /// 确定旧侧来源。
    private func resolveOldSource(
        file: DiffFile,
        pointers: (old: LFSPointer?, new: LFSPointer?)?,
        objectID: String?
    ) async throws -> SideSource {
        guard file.addedMode == nil else {
            return .absent
        }

        if let pointers {
            return pointers.old.map(SideSource.pointer) ?? .absent
        }

        guard let objectID else {
            return .absent
        }

        return Self.source(for: try await blob(objectID))
    }

    /// 确定新侧来源：工作区文件先按原样读取，若磁盘上仍是未展开的指针文件则同样按 LFS 指针解析。
    private func resolveNewSource(
        file: DiffFile,
        path: String,
        newFromWorkingTree: Bool,
        pointers: (old: LFSPointer?, new: LFSPointer?)?,
        objectID: String?
    ) async throws -> SideSource {
        guard file.deletedMode == nil else {
            return .absent
        }

        if newFromWorkingTree {
            // 工作区路径只作为数据交给文件访问层，服务器上的路径不进入本机文件 API。
            let absolute = runner.location.path + "/" + path

            guard let data = try await RepositoryFiles(runner: runner).read([absolute])[absolute] else {
                return .absent
            }

            return Self.source(for: data)
        }

        if let pointers {
            return pointers.new.map(SideSource.pointer) ?? .absent
        }

        guard let objectID else {
            return .absent
        }

        return Self.source(for: try await blob(objectID))
    }

    /// 批量读取所有指针对应的 LFS 对象；没有指针时不访问配置与文件系统。
    private func readLFSObjects(for sources: [SideSource]) async throws -> [String: Data] {
        var uniqueOIDs: [String] = []
        var pointersByOID: [String: LFSPointer] = [:]

        for source in sources {
            guard case .pointer(let pointer) = source else {
                continue
            }

            if pointersByOID[pointer.oid] == nil {
                uniqueOIDs.append(pointer.oid)
                pointersByOID[pointer.oid] = pointer
            }
        }

        guard !uniqueOIDs.isEmpty else {
            return [:]
        }

        let objectsDirectory = try await lfsObjectsDirectory()
        let pairs = uniqueOIDs.compactMap { oid -> (oid: String, path: String)? in
            guard let pointer = pointersByOID[oid] else {
                return nil
            }

            return (oid, objectsDirectory + "/" + pointer.objectRelativePath)
        }

        let files = try await RepositoryFiles(runner: runner).read(pairs.map(\.path))
        var resolved: [String: Data] = [:]

        for pair in pairs {
            if let data = files[pair.path] {
                resolved[pair.oid] = data
            }
        }

        return resolved
    }

    /// 定位仓库所在机器上的 LFS `objects/` 目录：优先遵循 `lfs.storage`，默认位于公共 Git 目录下的 `lfs/objects`。
    ///
    /// 使用 `--git-common-dir` 而非 `--git-path`：链接工作树共享主仓库的 `lfs/objects`，而 `--git-path` 会落进工作树私有目录。
    private func lfsObjectsDirectory() async throws -> String {
        async let commonDirData = runner.run(["rev-parse", "--path-format=absolute", "--git-common-dir"])
        async let storageResult = runner.execute(
            ["config", "-z", "--type=path", "--get-regexp", Self.storageConfigPattern],
            acceptedExitCodes: [0, 1]
        )

        let commonDir = Self.trimTrailingSlash(
            String(decoding: try await commonDirData, as: UTF8.self).trimmingCharacters(in: .newlines)
        )

        let storageConfig = try ConfigRecords.parse(
            await storageResult.standardOutput,
            pattern: Self.storageConfigPattern,
            context: "lfs storage"
        )

        guard let configured = ConfigRecords.nonEmpty(storageConfig["lfs.storage"]) else {
            return commonDir + "/lfs/objects"
        }

        let normalized = Self.trimTrailingSlash(configured)

        // 绝对路径直接使用，相对路径按 Git LFS 规则相对于公共 Git 目录解析。
        if normalized.hasPrefix("/") {
            return normalized + "/objects"
        }

        return commonDir + "/" + normalized + "/objects"
    }

    /// 将中间来源转为最终读取结果，校验已读到的 LFS 对象大小与指针声明一致。
    private func finalize(_ source: SideSource, objects: [String: Data]) -> DiffImageSideContent? {
        switch source {
        case .absent:
            return nil

        case .data(let data):
            return .data(data)

        case .pointer(let pointer):
            guard let data = objects[pointer.oid], Int64(data.count) == pointer.size else {
                return .missingLFSObject(pointer)
            }

            return .data(data)
        }
    }

    /// 对象内容只由哈希决定，按哈希复用。
    private func blob(_ id: String) async throws -> Data {
        guard GitObjectID.isValid(id) else {
            throw RepositoryReadError.invalidQuery
        }

        return try await runner.immutableRun(["cat-file", "blob", id])
    }
}
