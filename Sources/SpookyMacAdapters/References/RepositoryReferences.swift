import Foundation
import SpookyDomain

// MARK: - RepositoryReferences

/// 引用读写的业务边界，名称校验和写入都经过统一 Git 执行器。
public struct RepositoryReferences: Sendable {
    /// 本机与服务器使用相同参数协议。
    public let runner: GitRunner

    /// 创建引用服务，不执行隐式操作。
    public init(runner: GitRunner) {
        self.runner = runner
    }

    /// 输入时清理必然非法的字符；尾部约束留给 Git 校验，保留打字过程。
    public static func normalizedName(_ value: String) -> String {
        var result = ""

        for scalar in value.precomposedStringWithCanonicalMapping.unicodeScalars {
            if CharacterSet.whitespacesAndNewlines.contains(scalar) {
                result.append("-")
            } else if scalar.value >= 32, scalar.value != 127, !"~^:?*[\\".unicodeScalars.contains(scalar) {
                result.unicodeScalars.append(scalar)
            }
        }

        result = result.replacingOccurrences(of: "@{", with: "")
        while result.contains("..") { result = result.replacingOccurrences(of: "..", with: ".") }
        while result.contains("//") { result = result.replacingOccurrences(of: "//", with: "/") }
        while let first = result.first, "-/.".contains(first) { result.removeFirst() }
        result = result.replacingOccurrences(of: "/.", with: "/")
        return result
    }

    /// 新建本地分支与本地分支改名在输入时的规范化：空白与 `~ : ? * [` 换成 “-”，`^ \` 与控制字符删掉，
    /// 连续的 “.” 与 “/” 合并，删掉 “@{” 与末尾的 “.lock”。
    ///
    /// 开头的 “-” 保留，交给名称校验说明能否使用；开头的 “/” 与 “.” 照旧删掉。
    public static func normalizedBranchName(_ value: String) -> String {
        var result = ""

        for scalar in value.precomposedStringWithCanonicalMapping.unicodeScalars {
            let replaced = CharacterSet.whitespacesAndNewlines.contains(scalar)
                || "~:?*[".unicodeScalars.contains(scalar)

            if replaced {
                result.append("-")
            } else if scalar.value >= 32, scalar.value != 127, !"^\\".unicodeScalars.contains(scalar) {
                result.unicodeScalars.append(scalar)
            }
        }

        result = result.replacingOccurrences(of: "@{", with: "")
        while result.contains("..") { result = result.replacingOccurrences(of: "..", with: ".") }
        while result.contains("//") { result = result.replacingOccurrences(of: "//", with: "/") }
        while let first = result.first, "/.".contains(first) { result.removeFirst() }
        result = result.replacingOccurrences(of: "/.", with: "/")
        while result.hasSuffix(".lock") { result.removeLast(5) }

        return result
    }

    /// 一次读取全部引用，另一次读取远端名字，再一次读取分支的附加信息；三者并发，空仓库也是合法快照。
    public func snapshot() async throws -> ReferenceSnapshot {
        async let refs = runner.run([
            "for-each-ref", "--sort=refname",
            "--format=" + RepositoryReference.format,
            "refs/heads", "refs/remotes", "refs/tags",
        ])
        async let config = runner.execute(
            ["config", "-z", "--get-regexp", "^remote\\."],
            acceptedExitCodes: [0, 1]
        )
        async let branchMetadata = metadata()
        let references = try RepositoryReference.parse(await refs)
        let configuration = try await config.standardOutput
        var settings: [String: [Data]] = [:]

        // 配置键的第一和最后一个点包住远端名，名字本身可含点。
        for record in configuration.split(separator: 0) {
            let key = String(decoding: record.prefix { $0 != 10 }, as: UTF8.self)

            guard key.hasPrefix("remote.") else {
                throw RepositoryReadError.malformedOutput("remote config")
            }

            // `remote.pushDefault` 这类不属于某个远端的键不产生远端
            guard let name = RemoteConfiguration.remoteName(inKey: key) else { continue }

            // 每条配置连同结尾的分隔一起计入所属远端的摘要，相邻两条的边界不会混淆
            settings[name, default: []].append(record + [0])
        }

        return try await ReferenceSnapshot(
            references: references,
            remotes: settings.keys.sorted().map { RepositoryRemote(name: $0) },
            metadata: branchMetadata,
            remoteSettingsDigests: settings.mapValues { chunks in
                runner.transport.crypto.sha256Hex(chunks)
            }
        )
    }

    /// 两侧均用快照中的哈希查询，避免刷新途中引用移动改变计数含义；同一对哈希的计数不变，按哈希复用。
    public func divergence(local: String, upstream: String) async throws -> ReferenceDivergence {
        guard GitObjectID.isValid(local), GitObjectID.isValid(upstream) else {
            throw RepositoryReadError.invalidQuery
        }
        return try ReferenceDivergence.parse(
            await runner.immutableRun([
                "rev-list", "--left-right", "--count", local + "..." + upstream, "--",
            ])
        )
    }

    /// 快照中所有本地分支相对上游的计数；各分支并发查询，上游已删除的分支不计数。
    public func divergences(in snapshot: ReferenceSnapshot) async throws -> [String: ReferenceDivergence] {
        let pairs = snapshot.references.filter(\.isLocal).compactMap { reference in
            snapshot.references.first { $0.id == reference.upstream }
                .map { (reference.id, reference.objectID, $0.objectID) }
        }

        return try await divergences(of: pairs)
    }

    /// 快照中设了父分支的本地分支相对父分支的计数；父分支已删除的分支不计数。
    public func parentDivergences(in snapshot: ReferenceSnapshot) async throws -> [String: ReferenceDivergence] {
        let pairs = snapshot.references.filter(\.isLocal).compactMap { reference in
            snapshot.metadata(for: reference.id).parent
                .flatMap { parent in snapshot.references.first { $0.id == parent } }
                .map { (reference.id, reference.objectID, $0.objectID) }
        }

        return try await divergences(of: pairs)
    }

    /// 以 Git 的分支规则校验，拒绝前一分支快捷写法、选项形式、控制字符与和对象哈希混淆的名字；
    /// 拒绝时带上原因，Git 拒绝的另带上 `check-ref-format` 的结果。
    public func validate(name: String) async throws {
        guard Self.isPlausibleName(name) else {
            throw ReferenceError.invalidName(name, problem: Self.nameProblem(name))
        }

        try await checkFormat(["--branch", name], rejecting: name) { value, result in
            .invalidName(value, problem: Self.nameProblem(value) ?? .other, output: result)
        }
    }

    /// 新建并检出使用同一条 switch，检出失败不会遗留已创建的分支；置顶与父分支在同一个仓库操作里写入。
    ///
    /// - Parameters:
    ///   - pinned: 是否置顶新分支。
    ///   - parent: 父分支的完整引用名；为 nil 时不设置。
    public func create(
        name: String,
        startingAt start: String,
        track: Bool,
        checkout: Bool,
        pinned: Bool = false,
        parent: String? = nil
    ) async throws {
        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)

            try await service.validate(name: name)
            let revision = try await service.resolve(start)
            let target = track ? start : revision
            guard !track || start.hasPrefix("refs/heads/") || start.hasPrefix("refs/remotes/") else {
                throw RepositoryReadError.invalidQuery
            }
            let command = checkout ? ["switch", "-c", name] : ["branch", name]
            _ = try await runner.run(command + [track ? "--track=direct" : "--no-track", target])

            // 分支已经建好，附加信息写在它的配置段里
            if pinned {
                try await service.setPinned(true, branches: ["refs/heads/" + name])
            }

            if let parent {
                try await service.setParent(parent, of: "refs/heads/" + name)
            }
        }
    }

    /// 先新建分支并写入置顶与父分支，再检出它；两步在同一个仓库操作里执行。
    ///
    /// 检出被 Git 拒绝时分支保留，抛出 ``ReferenceError/createdBranchCheckoutFailed(_:_:)``；取消与连接失败照常抛出。
    ///
    /// - Parameters:
    ///   - pinned: 是否置顶新分支。
    ///   - parent: 父分支的完整引用名；为 nil 时不设置。
    ///   - beforeCheckout: 分支建好、检出之前执行，如把新建单独记成一步撤销。
    public func createThenCheckOut(
        name: String,
        startingAt start: String,
        track: Bool,
        pinned: Bool = false,
        parent: String? = nil,
        beforeCheckout: (@Sendable (GitRunner) async -> Void)? = nil
    ) async throws {
        try await runner.writeTransaction { runner in
            let service = Self(runner: runner)

            try await service.create(
                name: name,
                startingAt: start,
                track: track,
                checkout: false,
                pinned: pinned,
                parent: parent
            )

            await beforeCheckout?(runner)

            do {
                try await service.checkout("refs/heads/" + name)
            } catch let error as GitError where !error.isCancelled {
                throw ReferenceError.createdBranchCheckoutFailed(name, error)
            }
        }
    }

    /// 只检出明确的本地分支；不存在时不猜测远端，也不把名字解释为文件。
    public func checkout(_ reference: String) async throws {
        guard reference.hasPrefix("refs/heads/") else { throw RepositoryReadError.invalidQuery }
        _ = try await runner.run(["switch", "--no-guess", "--", String(reference.dropFirst(11))])
    }

    /// 普通删除保留 Git 的未合并保护，强制删除用 `-D`；多个分支一条命令删除，Git 删掉能删的。
    ///
    /// 普通删除因未合并失败时抛出 ``ReferenceError/unmergedBranches(_:_:)``，带上未合并分支与 Git 原文，供强制删除。
    public func delete(_ references: [String], force: Bool = false) async throws {
        guard !references.isEmpty, references.allSatisfy({ $0.hasPrefix("refs/heads/") }) else {
            throw RepositoryReadError.invalidQuery
        }

        do {
            _ = try await runner.run(
                ["branch", force ? "-D" : "-d", "--"] + references.map { String($0.dropFirst(11)) }
            )
        } catch let error as GitError where error.category == .branchNotMerged {
            let unmerged = Self.unmergedBranches(in: error.message)
            throw ReferenceError.unmergedBranches(unmerged.map { "refs/heads/" + $0 }, error)
        }
    }

    /// 起点解析只接受一个提交，--end-of-options 阻止输入成为 Git 选项。
    public func resolve(_ revision: String) async throws -> String {
        let output = try await runner.run([
            "rev-parse", "--verify", "--end-of-options", revision + "^{commit}",
        ])
        let value = String(decoding: output, as: UTF8.self).trimmingCharacters(in: .newlines)
        guard GitObjectID.isValid(value) else { throw RepositoryReadError.malformedOutput("rev-parse") }
        return value
    }

}

// MARK: - Private

extension RepositoryReferences {
    /// 并发读取每一对哈希的计数，以分支的完整引用名为键；并发度由仓库队列的主机槽统一限制，服务器上不会超出会话上限。
    ///
    /// - Parameter pairs: 分支的完整引用名、分支顶端与比较对象的顶端。
    private func divergences(of pairs: [(String, String, String)]) async throws -> [String: ReferenceDivergence] {
        try await withThrowingTaskGroup(of: (String, ReferenceDivergence).self) { group in
            for (id, local, upstream) in pairs {
                group.addTask {
                    (id, try await divergence(local: local, upstream: upstream))
                }
            }

            var counts: [String: ReferenceDivergence] = [:]

            for try await (id, divergence) in group {
                counts[id] = divergence
            }

            return counts
        }
    }
}
