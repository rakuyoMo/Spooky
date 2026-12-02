import Foundation
import SpookyDomain

// MARK: - Conflict Operations

extension WorkingCopyOperations {
    /// 冲突向导的三方原文与工作区文件：三个对象经一次 `cat-file --batch` 取回，服务器上的工作区文件由包装器读取。
    public func conflictContents(of entry: StatusEntry) async throws -> ConflictContents {
        guard let stages = entry.conflict else {
            throw WorkingCopyError.unsupportedFile
        }

        let hashes = [stages.base, stages.ours, stages.theirs].compactMap { $0 }
        let path = runner.location.path + "/" + entry.path

        // 对象与工作区文件互不依赖，并发读取；服务器上只占一次往返的等待时间
        async let objects = blobs(hashes)
        async let worktree = stages.existsInWorktree
            ? RepositoryFiles(runner: runner).readWithModificationDates([path])[path]
            : nil

        let found = try await objects
        let file = try await worktree

        return ConflictContents(
            base: stages.base.flatMap { found[$0] },
            ours: stages.ours.flatMap { found[$0] },
            theirs: stages.theirs.flatMap { found[$0] },
            worktree: file?.data,
            worktreeModified: file?.modified
        )
    }

    /// 把冲突文件的工作区恢复到指定版本，索引里的冲突保持不变。
    ///
    /// - Parameters:
    ///   - entries: 要恢复的文件；重新生成冲突也接受已经标记解决、仍有 resolve-undo 记录的文件。
    ///   - version: 恢复到的版本；缺少该版本的文件跳过，全部缺少时抛出 ``ConflictResolutionError/versionUnavailable``。
    public func restoreConflicts(_ entries: [StatusEntry], to version: ConflictVersion) async throws {
        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)

            let paths = try await service.restorablePaths(entries, version: version)

            guard !paths.isEmpty else {
                throw ConflictResolutionError.versionUnavailable
            }

            // 路径都经 NUL 输入传递；checkout-index 不认路径规格，按字面读取 stdin 里的路径
            let arguments: [String] =
                switch version {
                case .unmerged: ["--literal-pathspecs", "checkout", "--merge"] + Self.pathInputOptions
                case .ours: ["--literal-pathspecs", "checkout", "--ours"] + Self.pathInputOptions
                case .theirs: ["--literal-pathspecs", "checkout", "--theirs"] + Self.pathInputOptions
                case .base: ["checkout-index", "-f", "--stage=1", "-z", "--stdin"]
                }

            _ = try await runner.run(arguments, input: Self.pathInput(paths))
        }
    }
}

// MARK: - Batch Output

extension WorkingCopyOperations {
    /// 解析 `cat-file --batch` 的输出：每个对象是 `<oid> <type> <size>\n<内容>\n`，不存在的对象是 `<oid> missing\n`。
    static func parseBatch(_ output: Data) throws -> [String: Data] {
        var objects: [String: Data] = [:]
        var index = output.startIndex

        while index < output.endIndex {
            guard let newline = output[index...].firstIndex(of: 10) else {
                throw RepositoryReadError.malformedOutput("cat-file")
            }

            let header = String(decoding: output[index ..< newline], as: UTF8.self).split(separator: " ")
            index = output.index(after: newline)

            // 子模块等不在本仓库对象库里的对象报告为 missing，这一侧没有可显示的内容
            if header.count == 2, header[1] == "missing" {
                continue
            }

            // 内容按声明的字节数截取，内容里的换行与 NUL 都不影响切分
            guard
                header.count == 3,
                GitObjectID.isValid(String(header[0])),
                let size = Int(header[2]), size >= 0,
                output.distance(from: index, to: output.endIndex) > size,
                output[output.index(index, offsetBy: size)] == 10
            else {
                throw RepositoryReadError.malformedOutput("cat-file")
            }

            let end = output.index(index, offsetBy: size)
            objects[String(header[0])] = Data(output[index ..< end])
            index = output.index(after: end)
        }

        return objects
    }
}

// MARK: - Private

extension WorkingCopyOperations {
    /// 按哈希一次取回多个对象；对象内容不可变，结果按哈希复用。
    private func blobs(_ hashes: [String]) async throws -> [String: Data] {
        guard !hashes.isEmpty else {
            return [:]
        }

        let input = Data(hashes.map { $0 + "\n" }.joined().utf8)
        return try Self.parseBatch(try await runner.immutableRun(["cat-file", "--batch"], input: input))
    }

    /// 当前状态中可以恢复到指定版本的冲突文件路径。
    private func restorablePaths(_ entries: [StatusEntry], version: ConflictVersion) async throws -> [String] {
        let wanted = Set(entries.map(\.path))
        let conflicted = try await runner.status().entries.filter { $0.kind == .conflicted && wanted.contains($0.path) }

        let available = conflicted.filter { entry in
            switch version {
            case .unmerged: true
            case .ours: entry.conflict?.ours != nil
            case .theirs: entry.conflict?.theirs != nil
            case .base: entry.conflict?.base != nil
            }
        }

        guard version == .unmerged else {
            return available.map(\.path)
        }

        // 已经标记解决的文件靠 Git 的 resolve-undo 记录重新生成冲突
        let resolved = try OperationProgress.parseResolveUndo(
            try await runner.run(["ls-files", "--resolve-undo", "-z"])
        )

        let resolvedOnly = wanted
            .subtracting(conflicted.map(\.path))
            .filter(resolved.contains)

        return available.map(\.path) + resolvedOnly.sorted()
    }
}
