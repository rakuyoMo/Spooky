import Foundation
import SpookyDomain

// MARK: - RepositoryFileError

/// 文件访问失败的类别，界面负责本地化，底层诊断保留在关联的命令结果中。
public enum RepositoryFileError: Error, Sendable {
    /// 路径包含不受支持的换行或空字符。
    case unsupportedPath

    /// 文件超过当前内容读取上限。
    case tooLarge

    /// 服务器上没有可用的废纸篓。
    case trashUnavailable

    /// 要从废纸篓移回的项位置不明、已不在废纸篓里，或原位置已被占用。
    case trashedItemsUnavailable
}

// MARK: - RepositoryFiles

/// 工作区所在机器的文件访问边界：服务器上的文件由 B 上的包装器读写与流式传输，远端路径不交给本机文件 API。
public struct RepositoryFiles: Sendable {
    /// 一次读取随记录取回的内容的总字节数上限，超出的文件由大文件流式通道取回。
    static let inlineReadBudget = 16 * 1024 * 1024

    /// 单文件读取允许的最大字节数（256 MiB）。
    private static let maxReadBytes = 256 * 1024 * 1024

    /// 文件访问与 Git 使用相同的仓库和 SSH 会话。
    let runner: GitRunner

    /// 建立文件访问服务，不立即访问磁盘或网络。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 使用映射读取并验证上限，避免把异常大的状态文件复制进内存。
    private static func boundedRead(_ url: URL) throws -> Data {
        let data = try Data(contentsOf: url, options: .mappedIfSafe)

        guard data.count <= maxReadBytes else {
            throw RepositoryFileError.tooLarge
        }

        return data
    }

    /// 本机文件的修改时间；读不到属性时为 nil。
    private static func modificationDate(_ url: URL) -> Date? {
        (try? FileManager.default.attributesOfItem(atPath: url.path))?[.modificationDate] as? Date
    }

    /// 批量读取已定位的绝对路径；缺失文件不进入快照，权限与传输失败仍抛错。
    public func read(_ paths: [String]) async throws -> [String: Data] {
        try await snapshot(paths, preservingDates: false).mapValues(\.data)
    }

    /// 从本机 Git 元数据的已定位路径中筛出存在的目录，目录内容保持在文件系统上。
    func existingLocalDirectories(_ paths: [String]) -> [String] {
        guard runner.remote == nil else {
            return []
        }

        return paths.filter {
            var directory: ObjCBool = false
            return FileManager.default.fileExists(atPath: $0, isDirectory: &directory) && directory.boolValue
        }
    }

    /// 批量读取已定位的绝对路径，连同文件在工作区所在机器上的修改时间；缺失文件不进入结果。
    ///
    /// 服务器上的修改时间精确到秒。
    public func readWithModificationDates(_ paths: [String]) async throws -> [String: (data: Data, modified: Date?)] {
        try await snapshot(paths, preservingDates: true)
    }

    /// 读取文件内容与修改时间。
    ///
    /// - Parameters:
    ///   - paths: 工作区所在机器上的绝对路径。
    ///   - preservingDates: 是否取修改时间；不取时结果里的时间都是 nil。
    private func snapshot(
        _ paths: [String],
        preservingDates: Bool
    ) async throws -> [String: (data: Data, modified: Date?)] {
        guard !paths.isEmpty else {
            return [:]
        }

        guard let remote = runner.remote else {
            var result: [String: (data: Data, modified: Date?)] = [:]

            for path in paths {
                let url = URL(fileURLWithPath: path)

                do {
                    result[path] = (
                        try Self.boundedRead(url),
                        preservingDates ? Self.modificationDate(url) : nil
                    )
                } catch let error as CocoaError where error.code == .fileReadNoSuchFile {
                    continue
                }
            }

            return result
        }

        // 一次往返取回内容与修改时间，不存在的文件不进结果；超出内联预算的大文件再经远端大文件通道取回
        let records = try await remote.readFiles(paths, inlineBudget: Self.inlineReadBudget)
        var contents: [String: (data: Data, modified: Date?)] = [:]
        var oversized: [(path: String, modified: Date)] = []

        for (path, record) in zip(paths, records) {
            switch record {
            case .missing:
                continue

            case .content(let data, let modified):
                contents[path] = (data, preservingDates ? modified : nil)

            case .oversized(let modified):
                oversized.append((path, modified))
            }
        }

        let fetched = try await fetchOversized(oversized.map(\.path))

        // 读取之后又被删掉的大文件同样按不存在处理
        for (path, modified) in oversized {
            guard let data = fetched[path] else {
                continue
            }

            contents[path] = (data, preservingDates ? modified : nil)
        }

        return contents
    }

    /// 写入文件；本机写入沿用原文件的权限。
    ///
    /// 服务器上先写进目标所在目录的临时文件，写完再改名替换，中途出错、断线或取消时原文件不变；
    /// 目标是符号链接时替换它最终指向的文件，已有文件的权限位照旧。
    public func write(_ data: Data, to path: String) async throws {
        try await runner.writeTransaction { runner in
            guard let remote = runner.remote else {
                try data.write(to: URL(fileURLWithPath: path))
                return
            }

            try await remote.replaceFile(
                path,
                size: data.count,
                input: data,
                transaction: runner.transaction
            )
        }
    }

    /// 把工作区所在机器上的文件复制到本机指定位置；文件不存在、没有权限时都抛出。
    ///
    /// - Parameters:
    ///   - path: 工作区所在机器上的绝对路径。
    ///   - destination: 本机目标文件，必须尚不存在。
    public func download(_ path: String, to destination: URL) async throws {
        guard let remote = runner.remote else {
            try FileManager.default.copyItem(at: URL(fileURLWithPath: path), to: destination)
            return
        }

        // 先一次往返读取，内容在内联预算之内时直接写到目标
        let record = try await remote.readFiles([path], inlineBudget: Self.inlineReadBudget).first ?? .missing

        switch record {
        case .content(let data, _):
            try data.write(to: destination)

        case .oversized:
            let found = try await remote.downloadFile(path, to: destination)

            guard found else {
                throw CocoaError(.fileReadNoSuchFile, userInfo: [NSFilePathErrorKey: path])
            }

        case .missing:
            throw CocoaError(.fileReadNoSuchFile, userInfo: [NSFilePathErrorKey: path])
        }
    }

    /// 永久删除明确选中的文件，不递归进入嵌套仓库。
    func remove(_ paths: [String]) async throws {
        guard !paths.isEmpty else {
            return
        }

        guard let remote = runner.remote else {
            for path in paths {
                try FileManager.default.removeItem(at: URL(fileURLWithPath: path))
            }

            return
        }

        try await remote.removeFiles(paths, transaction: runner.transaction)
    }

    /// 把工作区所在机器上的文件移到新位置，目标已存在时不覆盖。
    ///
    /// - Parameters:
    ///   - path: 原文件的绝对路径。
    ///   - destination: 目标的绝对路径，所在目录必须已存在。
    func move(_ path: String, to destination: String) async throws {
        try await runner.writeTransaction { runner in
            guard let remote = runner.remote else {
                guard !FileManager.default.fileExists(atPath: destination) else {
                    throw WorkingCopyFileError.destinationExists
                }

                try FileManager.default.moveItem(
                    at: URL(fileURLWithPath: path),
                    to: URL(fileURLWithPath: destination)
                )
                return
            }

            try await remote.moveFile(path, to: destination, transaction: runner.transaction)
        }
    }

    /// 确保目录存在：本机与服务器都逐级创建，已存在的各级目录不算失败。
    ///
    /// - Parameter path: 目录的绝对路径。
    func createDirectory(_ path: String) async throws {
        guard let remote = runner.remote else {
            try FileManager.default.createDirectory(
                at: URL(fileURLWithPath: path),
                withIntermediateDirectories: true
            )
            return
        }

        try await remote.createDirectory(path, transaction: runner.transaction)
    }

    /// 删掉工作区所在机器上的一个目录及其全部内容，目录不存在时什么也不做。
    ///
    /// ``remove(_:)`` 只删文件，服务器经仓库连接在 B 上执行 `rm -rf`。
    ///
    /// - Parameter path: 目录的绝对路径。
    func removeTree(_ path: String) async throws {
        guard let remote = runner.remote else {
            if FileManager.default.fileExists(atPath: path) {
                try FileManager.default.removeItem(atPath: path)
            }

            return
        }

        try await remote.removeTree(path, transaction: runner.transaction)
    }

    /// 逐个通过远端大文件通道取回超出内联预算的文件；已消失的文件跳过，超出读取上限时抛 ``RepositoryFileError/tooLarge``。
    ///
    /// - Parameter paths: 工作区所在机器上的绝对路径。
    /// - Returns: 取回的内容。
    private func fetchOversized(_ paths: [String]) async throws -> [String: Data] {
        guard let remote = runner.remote, !paths.isEmpty else {
            return [:]
        }

        var contents: [String: Data] = [:]

        for path in paths {
            do {
                if let data = try await remote.readLargeFile(path, maxBytes: Self.maxReadBytes) {
                    contents[path] = data
                }
            } catch let error as GitError where error.category == .outputLimitExceeded {
                throw RepositoryFileError.tooLarge
            }
        }

        return contents
    }
}
