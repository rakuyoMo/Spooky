import Foundation
import SpookyCoreBindings
import SpookyDomain

// MARK: - RemoteFileRecord

/// 包装器的读取模式为一个路径写出的记录。
package enum RemoteFileRecord: Sendable, Equatable {
    /// 路径不存在。
    case missing

    /// 内容随记录一起取回；修改时间精确到秒。
    case content(Data, modified: Date)

    /// 超出内联预算，内容没有随记录取回；修改时间精确到秒。
    case oversized(modified: Date)
}

// MARK: - Files

extension RemoteConnection {
    /// 按顺序切开读取模式写出的二进制记录。
    ///
    /// - Parameters:
    ///   - output: 读取模式的标准输出。
    ///   - count: 请求的路径数。
    /// - Returns: 与路径一一对应的记录；记录数不符、类别不明或长度不对时为 nil。
    package static func records(in output: Data, count: Int) -> [RemoteFileRecord]? {
        guard count >= 0, let parsed = sshParseFileRecords(output: output, count: UInt64(count)) else {
            return nil
        }

        return parsed.map(convert)
    }

    /// 一次往返读取多个文件：前面已内联的字节数加上这个文件的大小不超过 `inlineBudget` 时，内容随记录取回。
    ///
    /// - Parameters:
    ///   - paths: B 上的绝对路径。
    ///   - inlineBudget: 随记录取回的内容的总字节数上限。
    /// - Returns: 与 `paths` 一一对应的记录。
    package func readFiles(_ paths: [String], inlineBudget: Int) async throws -> [RemoteFileRecord] {
        let budget = UInt64(max(0, inlineBudget))

        let records = try await performFileOperation { token in
            try await self.ffi.readFiles(paths: paths, inlineBudget: budget, cancelToken: token)
        }

        return records.map(Self.convert)
    }

    /// 经 `read-file` 读取单个超出内联预算的大文件到内存；文件缺失返回 `nil`，超出上限抛出 ``GitError``。
    ///
    /// - Parameters:
    ///   - path: B 上的绝对路径。
    ///   - maxBytes: 允许读取的最大字节数。
    package func readLargeFile(_ path: String, maxBytes: Int) async throws -> Data? {
        let limit = UInt64(max(0, maxBytes))

        return try await performFileOperation { token in
            try await self.ffi.readLargeFile(path: path, maxBytes: limit, cancelToken: token)
        }
    }

    /// 流式下载远端文件并直接落盘到本机指定路径；文件缺失返回 `false`。
    ///
    /// - Parameters:
    ///   - path: B 上的绝对路径。
    ///   - destination: 本机目标文件路径。
    package func downloadFile(_ path: String, to destination: URL) async throws -> Bool {
        try await performFileOperation { token in
            try await self.ffi.downloadFile(
                path: path,
                destinationPath: destination.path,
                cancelToken: token
            )
        }
    }

    /// 替换 B 上的一个文件：大文件或文件流式传输经滑动窗口写入，中途出错、断线或取消时原文件不变。
    ///
    /// - Parameters:
    ///   - path: 目标文件的绝对路径；是符号链接时替换它最终指向的文件，已有文件的权限位照旧。
    ///   - size: 新内容的字节数，包装器读满才替换。
    ///   - input: 内存里的新内容。
    ///   - inputFile: 本机上存着新内容的文件。
    ///   - transaction: 当前持有的仓库写事务句柄。
    package func replaceFile(
        _ path: String,
        size: Int,
        input: Data? = nil,
        inputFile: URL? = nil,
        transaction: RepositoryWriteHandle? = nil
    ) async throws {
        let byteCount = UInt64(max(0, size))
        let stdin = Self.makeProcessStdin(input: input, inputFile: inputFile)
        let txID = transaction?.remoteTransactionID

        try await performFileOperation { token in
            try await self.ffi.replaceFile(
                path: path,
                size: byteCount,
                stdin: stdin,

                // swiftformat:disable:next acronyms
                transactionId: txID,
                cancelToken: token
            )
        }
    }

    /// 永久删除 B 上的文件：按顺序删除，遇到第一个失败就停下；不删目录。
    ///
    /// - Parameters:
    ///   - paths: 文件的绝对路径。
    ///   - transaction: 当前持有的仓库写事务句柄。
    package func removeFiles(_ paths: [String], transaction: RepositoryWriteHandle? = nil) async throws {
        let txID = transaction?.remoteTransactionID

        try await performFileOperation { token in
            // swiftformat:disable:next acronyms
            try await self.ffi.removeFiles(paths: paths, transactionId: txID, cancelToken: token)
        }
    }

    /// 把 B 上的文件或目录移到新位置，目标已存在时不覆盖。
    ///
    /// - Parameters:
    ///   - path: 原位置的绝对路径。
    ///   - destination: 目标的绝对路径，所在目录必须已存在。
    ///   - transaction: 当前持有的仓库写事务句柄。
    /// - Throws: 目标已存在时抛出 ``WorkingCopyFileError/destinationExists``。
    package func moveFile(_ path: String, to destination: String, transaction: RepositoryWriteHandle? = nil) async throws {
        let txID = transaction?.remoteTransactionID

        let moved = try await performFileOperation { token in
            try await self.ffi.moveFile(
                path: path,
                destination: destination,

                // swiftformat:disable:next acronyms
                transactionId: txID,
                cancelToken: token
            )
        }

        guard moved else {
            throw WorkingCopyFileError.destinationExists
        }
    }

    /// 递归删除服务已核对过的 Git 元数据目录，沿用工作区连接的认证与写锁。
    package func removeTree(_ path: String, transaction: RepositoryWriteHandle?) async throws {
        let txID = transaction?.remoteTransactionID

        try await performFileOperation { token in
            // swiftformat:disable:next acronyms
            try await self.ffi.removeTree(path: path, transactionId: txID, cancelToken: token)
        }
    }

    /// 在 B 上从根目录起逐级建出目录，已存在的各级目录不算失败；新目录按登录时的 umask 取权限。
    ///
    /// - Parameters:
    ///   - path: 目录的绝对路径。
    ///   - transaction: 当前持有的仓库写事务句柄。
    package func createDirectory(_ path: String, transaction: RepositoryWriteHandle? = nil) async throws {
        let txID = transaction?.remoteTransactionID

        try await performFileOperation { token in
            // swiftformat:disable:next acronyms
            try await self.ffi.createDirectory(path: path, transactionId: txID, cancelToken: token)
        }
    }

    /// 在 B 上执行一个写入命令：与 Git 写命令一样占用本仓库的写槽与主机槽，在独立进程组里运行，取消经包装器确认。
    ///
    /// - Parameters:
    ///   - transaction: 当前持有的仓库写事务句柄。
    ///   - arguments: 记进结果与错误的业务参数。
    ///   - input: 内存里的标准输入。
    ///   - inputFile: 标准输入改从这个本机文件读取。
    ///   - acceptedExitCodes: 算作成功的退出码。
    ///   - command: 由包装器的路径得出 B 上的命令。
    /// - Returns: 命令的结果。
    package func performWrite(
        transaction: RepositoryWriteHandle? = nil,
        arguments: [String],
        input: Data? = nil,
        inputFile: URL? = nil,
        acceptedExitCodes: Set<Int32> = [0],
        command: @escaping @Sendable (String) -> [String]
    ) async throws -> GitCommandResult {
        try requireBundledWrapper()

        if repository == nil {
            _ = try await open()
        }

        let resolvedWrapper = wrapper ?? ""
        let fullCommand = command(resolvedWrapper)
        let stdin = Self.makeProcessStdin(input: input, inputFile: inputFile)
        let exitCodes = acceptedExitCodes.sorted()
        let txID = transaction?.remoteTransactionID

        let result = try await performFileOperation { token in
            try await self.ffi.executeRawOperation(
                command: fullCommand,
                arguments: arguments,
                stdin: stdin,
                acceptedExitCodes: exitCodes,
                outputMode: .buffered,
                allowsInteraction: true,
                writing: true,

                // swiftformat:disable:next acronyms
                transactionId: txID,
                acquireQuota: true,
                sink: nil,
                cancelToken: token
            )
        }

        return Self.convert(result)
    }

    /// 统一包装底层文件读写与目录操作，负责包装器校验、协作取消传递与错误映射。
    private func performFileOperation<T: Sendable>(
        _ operation: @escaping @Sendable (FfiCancelToken) async throws -> T
    ) async throws -> T {
        try requireBundledWrapper()

        do {
            return try await withRustCancellation(operation)
        } catch {
            throw Self.mapOperationError(error)
        }
    }
}
